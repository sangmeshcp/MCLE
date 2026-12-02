#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::template;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Secret lifecycle is generic CRUD; versions and their staging labels are kept on the secret
/// record (`_versions`) and served here.
pub struct SecretsManager {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(SecretsManager {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

const CURRENT: &str = "AWSCURRENT";
const PREVIOUS: &str = "AWSPREVIOUS";

fn not_found(msg: &str) -> CloudError {
    CloudError::not_found(msg).with_code("ResourceNotFoundException")
}

fn epoch(t: time::OffsetDateTime) -> Value {
    json!(t.unix_timestamp_nanos() as f64 / 1e9)
}

fn stages(v: &Value) -> Vec<String> {
    v["VersionStages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

impl SecretsManager {
    fn record(&self, ctx: &RequestContext, secret_id: &str) -> Result<CrudRecord, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let res = gen::CRUD_RESOURCES.iter().find(|r| r.type_name == "secret");
        let name = if secret_id.starts_with("arn:") {
            res.and_then(|r| r.hint("arn_template"))
                .and_then(|t| template::matches(t, secret_id))
                .and_then(|m| m.get("name").cloned())
                .unwrap_or_default()
        } else {
            secret_id.to_string()
        };
        self.generic
            .engine()
            .get(
                &ctx.sandbox,
                "secret",
                &format!("{account}/{region}/{name}"),
            )
            .ok_or_else(|| not_found("Secrets Manager can't find the specified secret."))
    }

    fn versions(rec: &CrudRecord) -> Vec<Value> {
        rec.body["_versions"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    /// Adds a version (or returns the existing one for a repeated token), moving AWSCURRENT
    /// and AWSPREVIOUS as Secrets Manager does.
    fn put_version(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let token = input
            .body_str("ClientRequestToken")
            .map(str::to_string)
            .unwrap_or_else(|| self.host.ids.uuid().to_string());
        let mut versions = Self::versions(&rec);
        if let Some(v) = versions.iter().find(|v| v["VersionId"] == token.as_str()) {
            return Ok(v.clone());
        }
        let wanted: Vec<String> = match input.body.get("VersionStages").and_then(Value::as_array) {
            Some(s) => s
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect(),
            None => vec![CURRENT.into()],
        };
        if wanted.iter().any(|s| s == CURRENT) {
            for v in &mut versions {
                let mut st = stages(v);
                st.retain(|s| s != PREVIOUS);
                if st.iter().any(|s| s == CURRENT) {
                    st.retain(|s| s != CURRENT);
                    st.push(PREVIOUS.into());
                }
                v["VersionStages"] = json!(st);
            }
        }
        let mut version = json!({"VersionId": token, "VersionStages": wanted, "CreatedDate": epoch(self.host.clock.now())});
        for k in ["SecretString", "SecretBinary"] {
            if let Some(v) = input.body.get(k) {
                version[k] = v.clone();
            }
        }
        versions.retain(|v| !stages(v).is_empty());
        versions.push(version.clone());
        let mut body = rec.body.clone();
        body["_versions"] = json!(versions);
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        Ok(version)
    }

    fn ident(rec: &CrudRecord) -> Value {
        json!({"ARN": rec.body["ARN"], "Name": rec.name})
    }

    fn versions_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let secret_id = input.body_str("SecretId").unwrap_or_default().to_string();
        let rec = self.record(ctx, &secret_id)?;
        Ok(match op {
            "PutSecretValue" => {
                let v = self.put_version(ctx, rec.clone(), input)?;
                let mut out = Self::ident(&rec);
                out["VersionId"] = v["VersionId"].clone();
                out["VersionStages"] = v["VersionStages"].clone();
                out
            }
            "GetSecretValue" => {
                let by_id = input.body_str("VersionId");
                let stage = input.body_str("VersionStage").unwrap_or(CURRENT);
                let v = Self::versions(&rec)
                    .into_iter()
                    .find(|v| match by_id {
                        Some(id) => v["VersionId"] == id,
                        None => stages(v).iter().any(|s| s == stage),
                    })
                    .ok_or_else(|| not_found(&format!("Secrets Manager can't find the specified secret value for staging label: {stage}")))?;
                let mut out = Self::ident(&rec);
                for k in [
                    "VersionId",
                    "SecretString",
                    "SecretBinary",
                    "VersionStages",
                    "CreatedDate",
                ] {
                    if let Some(x) = v.get(k) {
                        out[k] = x.clone();
                    }
                }
                out
            }
            "ListSecretVersionIds" => {
                let mut out = Self::ident(&rec);
                out["Versions"] = Self::versions(&rec)
                    .into_iter()
                    .map(|v| json!({"VersionId": v["VersionId"], "VersionStages": v["VersionStages"], "CreatedDate": v["CreatedDate"]}))
                    .collect();
                out
            }
            "UpdateSecretVersionStage" => {
                let stage = input
                    .body_str("VersionStage")
                    .unwrap_or_default()
                    .to_string();
                let from = input.body_str("RemoveFromVersionId");
                let to = input.body_str("MoveToVersionId");
                let mut versions = Self::versions(&rec);
                for v in &mut versions {
                    let id = v["VersionId"].as_str().unwrap_or_default().to_string();
                    let mut st = stages(v);
                    if Some(id.as_str()) == from || (to.is_some() && Some(id.as_str()) != to) {
                        st.retain(|s| *s != stage);
                    }
                    if Some(id.as_str()) == to && !st.contains(&stage) {
                        st.push(stage.clone());
                    }
                    v["VersionStages"] = json!(st);
                }
                let mut body = rec.body.clone();
                body["_versions"] = json!(versions);
                self.generic
                    .engine()
                    .replace(&ctx.sandbox, rec.clone(), body)?;
                Self::ident(&rec)
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    /// Adds `VersionId` (CreateSecret) or `VersionIdsToStages` (DescribeSecret) to a generic response.
    fn decorate(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        mut out: OpOutput,
    ) -> Result<OpOutput, CloudError> {
        if !matches!(op, "CreateSecret" | "DescribeSecret") {
            return Ok(out);
        }
        let Body::Json(ref mut v) = out.body else {
            return Ok(out);
        };
        let name = v["Name"].as_str().unwrap_or_default().to_string();
        let rec = self.record(ctx, &name)?;
        match op {
            "CreateSecret"
                if input
                    .body
                    .get("SecretString")
                    .or(input.body.get("SecretBinary"))
                    .is_some() =>
            {
                let version = self.put_version(ctx, rec, input)?;
                v["VersionId"] = version["VersionId"].clone();
            }
            "DescribeSecret" => {
                let map: serde_json::Map<String, Value> = Self::versions(&rec)
                    .into_iter()
                    .filter_map(|x| {
                        Some((
                            x["VersionId"].as_str()?.to_string(),
                            x["VersionStages"].clone(),
                        ))
                    })
                    .collect();
                if !map.is_empty() {
                    v["VersionIdsToStages"] = Value::Object(map);
                }
            }
            _ => {}
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for SecretsManager {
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
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.crud.is_none() {
            return Ok(OpOutput::json(self.versions_op(ctx, meta.name, &input)?));
        }
        let keep = input.clone();
        let out = self.generic.serve(ctx, meta, input).await?;
        self.decorate(ctx, meta.name, &keep, out)
    }
}
