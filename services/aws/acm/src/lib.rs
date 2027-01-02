#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod export;
mod private;

use base64::Engine as _;
use mcle_cloud_aws::targets::response_json;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_kms::KmsEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

/// Certificates are issued at once: DNS validation records are generated and already
/// satisfied, so `aws_acm_certificate_validation` and similar waiters complete.
pub struct Acm {
    generic: GenericCrudFacade,
    host: Host,
    kms: KmsEngine,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Acm {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        kms: KmsEngine::new(host),
    })
}

fn token(seed: &str, len: usize) -> String {
    let mut out = String::new();
    let mut n = 0u64;
    while out.len() < len {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (seed, n).hash(&mut h);
        out.push_str(&format!("{:016x}", h.finish()));
        n += 1;
    }
    out.truncate(len);
    out
}

fn validation(domain: &str, method: &str) -> Value {
    let apex = domain.trim_start_matches("*.");
    let mut v = json!({
        "DomainName": domain,
        "ValidationDomain": apex,
        "ValidationStatus": "SUCCESS",
        "ValidationMethod": method,
    });
    if method == "DNS" {
        v["ResourceRecord"] = json!({
            "Name": format!("_{}.{apex}.", token(apex, 32)),
            "Type": "CNAME",
            "Value": format!("_{}.{}.acm-validations.aws.", token(&format!("v:{apex}"), 32), token(&format!("z:{apex}"), 10)),
        });
    } else {
        v["ValidationEmails"] = json!([format!("admin@{apex}")]);
    }
    v
}

impl Acm {
    /// The account's certificate expiry setting.
    fn account_configuration(
        &self,
        ctx: &RequestContext,
        body: Option<&Value>,
    ) -> Result<OpOutput, CloudError> {
        let store: Store<Value> = Store::new(self.host.state.clone(), "acm-account");
        let key = match &ctx.scope {
            Scope::Aws { account, region } => format!("{account}/{region}"),
            _ => String::new(),
        };
        let Some(body) = body else {
            let days = store.get(&ctx.sandbox, &key).unwrap_or(json!(45));
            return Ok(OpOutput::json(
                json!({"ExpiryEvents": {"DaysBeforeExpiry": days}}),
            ));
        };
        let days = body["ExpiryEvents"]["DaysBeforeExpiry"]
            .as_u64()
            .filter(|d| (1..=45).contains(d))
            .ok_or_else(|| {
                CloudError::invalid("DaysBeforeExpiry must be between 1 and 45")
                    .with_code("ValidationException")
            })?;
        store.put(&ctx.sandbox, &key, &json!(days))?;
        Ok(OpOutput::json(json!({})))
    }

    fn request(&self, input: &mut OpInput) {
        let now = self.host.clock.now().unix_timestamp() as f64;
        let Some(body) = input.body.as_object_mut() else {
            return;
        };
        let domain = body
            .get("DomainName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut sans: Vec<String> = body
            .get("SubjectAlternativeNames")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if !sans.contains(&domain) {
            sans.insert(0, domain.clone());
        }
        let method = body
            .get("ValidationMethod")
            .and_then(Value::as_str)
            .unwrap_or("DNS")
            .to_string();
        let year = 395.0 * 86_400.0;
        body.insert("SubjectAlternativeNames".into(), json!(sans));
        body.insert(
            "SubjectAlternativeNameSummaries".into(),
            json!(sans.clone()),
        );
        body.insert(
            "DomainValidationOptions".into(),
            json!(sans
                .iter()
                .map(|d| validation(d, &method))
                .collect::<Vec<_>>()),
        );
        body.insert("Subject".into(), json!(format!("CN={domain}")));
        body.insert("Serial".into(), json!(token(&domain, 32)));
        body.insert("IssuedAt".into(), json!(now));
        body.insert("NotBefore".into(), json!(now));
        body.insert("NotAfter".into(), json!(now + year));
        body.insert("InUse".into(), json!(false));
        if body.get("Tags").is_none() {
            body.insert("Tags".into(), json!([]));
        }
    }

    fn import(&self, input: &mut OpInput) {
        let now = self.host.clock.now().unix_timestamp() as f64;
        if let Some(body) = input.body.as_object_mut() {
            for field in ["Certificate", "CertificateChain"] {
                let pem = body
                    .get(field)
                    .and_then(Value::as_str)
                    .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                    .and_then(|raw| String::from_utf8(raw).ok());
                if let Some(pem) = pem {
                    body.insert(field.into(), json!(pem));
                }
            }
            body.remove("PrivateKey");
            body.insert("Type".into(), json!("IMPORTED"));
            body.insert("Issuer".into(), json!("Imported"));
            body.insert("DomainValidationOptions".into(), json!([]));
            body.insert("ImportedAt".into(), json!(now));
            body.insert("NotBefore".into(), json!(now));
            body.insert("NotAfter".into(), json!(now + 365.0 * 86_400.0));
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
// Making a key can take a while: waiting for this one leaves the worker free.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[async_trait::async_trait]
impl ServiceFacade for Acm {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN.lock().await;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        match meta.name {
            "GetAccountConfiguration" => return self.account_configuration(ctx, None),
            "PutAccountConfiguration" => return self.account_configuration(ctx, Some(&input.body)),
            // The general tag operations take the certificate as `ResourceArn`.
            "ListTagsForResource" | "TagResource" | "UntagResource" => {
                input.body["CertificateArn"] = input.body["ResourceArn"].clone();
            }
            "RequestCertificate" => {
                let private = !input.body["CertificateAuthorityArn"].is_null();
                if private && !input.body["DomainValidationOptions"].is_null() {
                    return Err(CloudError::invalid(
                        "A private certificate has no domain validation",
                    )
                    .with_code("InvalidDomainValidationOptionsException"));
                }
                self.request(&mut input);
                if private {
                    let key = self.private(ctx, &mut input.body).await?;
                    let out = self.generic.serve_now(ctx, meta, input)?;
                    let arn = response_json(&out)["CertificateArn"].clone();
                    if let (Some(key), Some(arn)) = (key, arn.as_str()) {
                        self.private_keys().put(&ctx.sandbox, arn, &json!(key))?;
                    }
                    return Ok(out);
                }
            }
            "ExportCertificate" => {
                let read = gen::OPS
                    .iter()
                    .find(|o| o.name == "DescribeCertificate")
                    .ok_or_else(|| CloudError::internal("unknown op"))?;
                let described = self.generic.serve_now(ctx, read, input.clone())?;
                let record = &response_json(&described)["Certificate"];
                return Ok(OpOutput::json(self.export(ctx, &input.body, record)?));
            }
            "DeleteCertificate" => {
                let arn = input.body["CertificateArn"].as_str().unwrap_or_default();
                let arn = arn.to_string();
                let out = self.generic.serve_now(ctx, meta, input)?;
                self.private_keys().delete(&ctx.sandbox, &arn);
                return Ok(out);
            }
            "ImportCertificate" => self.import(&mut input),
            "RemoveTagsFromCertificate" => {
                let keys: Vec<Value> = input.body["Tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| t["Key"].clone())
                    .collect();
                input.body["TagKeys"] = json!(keys);
            }
            _ => {}
        }
        self.generic.serve_now(ctx, meta, input)
    }
}
