//! Publication of CA certificates and revocation lists to Cloud Storage. The writes are the
//! caller's own calls to Cloud Storage; a bucket MCLE makes has publicly readable objects.

use crate::{prefix, Cas};
use bytes::Bytes;
use mcle_cloud_gcp::aip::invalid;
use mcle_engine_pki::x509;
use mcle_sdk::{
    CallTarget, CloudError, CloudId, InternalCall, RequestContext, ResourceId, SandboxId,
};
use serde_json::{json, Value};

const CERTIFICATE_FILE: &str = "ca.crt";
const LIST_FILE: &str = "crl.crl";

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect()
}

/// Where an authority's files are read from, for what its pool publishes.
fn access_urls(base: &str, options: &Value, place: &Value) -> Value {
    let url = |file: &str| {
        let object = format!("{}/{file}", place["dir"].as_str().unwrap_or_default());
        format!(
            "{base}/download/storage/v1/b/{}/o/{}?alt=media",
            place["bucket"].as_str().unwrap_or_default(),
            encode(&object)
        )
    };
    let mut out = json!({});
    if options["publishCaCert"] == true {
        out["caCertificateAccessUrl"] = json!(url(CERTIFICATE_FILE));
    }
    if options["publishCrl"] == true {
        out["crlAccessUrls"] = json!([url(LIST_FILE)]);
    }
    out
}

impl Cas {
    /// Decides where a new authority publishes, and fills its `accessUrls`.
    pub(crate) fn place(&self, base: &str, pool: &Value, body: &mut Value) -> Value {
        let (bucket, managed) = match body["gcsBucket"].as_str().filter(|b| !b.is_empty()) {
            Some(b) => (b.to_string(), false),
            None => (format!("privateca-content-{}", self.host.ids.hex(24)), true),
        };
        let place = json!({
            "bucket": bucket,
            "dir": self.host.ids.uuid().to_string(),
            "managed": managed,
        });
        body["accessUrls"] = access_urls(base, &pool["publishingOptions"], &place);
        place
    }

    async fn storage(
        &self,
        ctx: &RequestContext,
        method: &str,
        path: String,
        query: Vec<(String, String)>,
        body: Value,
        raw: Vec<u8>,
    ) -> Result<(), CloudError> {
        let kind = match raw.is_empty() {
            true => "application/json",
            false => "application/pkix-cert",
        };
        let call = InternalCall {
            cloud: CloudId::GCP,
            target: CallTarget::Rest {
                method: method.into(),
                path,
            },
            sandbox: ctx.sandbox.clone(),
            principal: ctx.principal.clone(),
            scope: ctx.scope.clone(),
            query,
            headers: vec![
                ("host".into(), "storage.googleapis.com".into()),
                ("content-type".into(), kind.into()),
            ],
            body,
            raw: Bytes::from(raw),
            origin: ResourceId::GcpName {
                service: Some("privateca.googleapis.com".into()),
                path: String::new(),
            },
            depth: 1,
        };
        self.host.invoker()?.call(call).await.map(|_| ())
    }

    /// A `gcsBucket` must be there, and readable by the caller.
    pub(crate) async fn require_bucket(
        &self,
        ctx: &RequestContext,
        bucket: &str,
    ) -> Result<(), CloudError> {
        let path = format!("/storage/v1/b/{}", encode(bucket));
        self.storage(ctx, "GET", path, Vec::new(), Value::Null, Vec::new())
            .await
            .map_err(|e| invalid(format!("gcsBucket {bucket} cannot be used: {}", e.message)))
    }

    /// Writes what `authority`'s pool publishes: its certificate and its latest list.
    pub(crate) async fn publish(
        &self,
        ctx: &RequestContext,
        authority: &str,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let Some((place, files)) = self.files(sb, authority)? else {
            return Ok(());
        };
        let bucket = place["bucket"].as_str().unwrap_or_default();
        if place["managed"] == true {
            let project = authority.split('/').nth(1).unwrap_or_default();
            let made = self
                .storage(
                    ctx,
                    "POST",
                    "/storage/v1/b".into(),
                    vec![("project".into(), project.into())],
                    json!({ "name": bucket }),
                    Vec::new(),
                )
                .await;
            match made {
                Err(e) if e.http_status != 409 => return Err(e),
                _ => {}
            }
        }
        for (file, data) in files {
            let object = format!("{}/{file}", place["dir"].as_str().unwrap_or_default());
            let mut query = vec![
                ("uploadType".to_string(), "media".to_string()),
                ("name".to_string(), object),
            ];
            if place["managed"] == true {
                query.push(("predefinedAcl".into(), "publicRead".into()));
            }
            let path = format!("/upload/storage/v1/b/{}/o", encode(bucket));
            self.storage(ctx, "POST", path, query, Value::Null, data)
                .await?;
        }
        Ok(())
    }

    /// The files to write and where, making the first revocation list when it is due.
    #[allow(clippy::type_complexity)]
    fn files(
        &self,
        sb: &SandboxId,
        authority: &str,
    ) -> Result<Option<(Value, Vec<(&'static str, Vec<u8>)>)>, CloudError> {
        let _guard = self.records.lock();
        let Some(body) = self.records.get(sb, authority) else {
            return Ok(None);
        };
        let pool = self.records.require(sb, &prefix(authority, 6))?;
        let options = &pool["publishingOptions"];
        let (certificate, list) = (
            options["publishCaCert"] == true,
            options["publishCrl"] == true,
        );
        let Some(own) = body["pemCaCertificates"][0]
            .as_str()
            .filter(|_| certificate || list)
        else {
            return Ok(None);
        };
        let der = options["encodingFormat"] == "DER";
        let encoded = |pem: &str, label: &str| match der {
            true => x509::blocks(pem, &[label])
                .and_then(|b| b.into_iter().next())
                .ok_or_else(|| CloudError::internal("unreadable PEM")),
            false => Ok(pem.as_bytes().to_vec()),
        };
        let mut files = Vec::new();
        if certificate {
            files.push((CERTIFICATE_FILE, encoded(own, "CERTIFICATE")?));
        }
        if list {
            let collection = format!("{authority}/certificateRevocationLists");
            if self.records.list(sb, &collection).is_empty() {
                self.publish_revocations(sb, authority)?;
            }
            if let Some((name, mut held)) = self.records.list(sb, &collection).into_iter().next() {
                let pem = held["pemCrl"].as_str().unwrap_or_default();
                files.push((LIST_FILE, encoded(pem, "X509 CRL")?));
                held["accessUrl"] = body["accessUrls"]["crlAccessUrls"][0].clone();
                self.records.put(sb, &name, &held)?;
            }
        }
        let place = self.keys.get(sb, authority).unwrap_or_default();
        Ok(Some((place, files)))
    }

    /// After a pool's publishing options change: its authorities' URLs and files follow.
    pub(crate) async fn republish_pool(
        &self,
        ctx: &RequestContext,
        pool: &str,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let authorities: Vec<String> = {
            let _guard = self.records.lock();
            let options = self.records.require(sb, pool)?["publishingOptions"].clone();
            let mut names = Vec::new();
            for (name, mut body) in self
                .records
                .list(sb, &format!("{pool}/certificateAuthorities"))
            {
                let place = self.keys.get(sb, &name).unwrap_or_default();
                body["accessUrls"] = access_urls(&ctx.public_base_url, &options, &place);
                self.records.put(sb, &name, &body)?;
                names.push(name);
            }
            names
        };
        for name in authorities {
            self.publish(ctx, &name).await?;
        }
        Ok(())
    }
}
