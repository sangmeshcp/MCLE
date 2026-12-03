#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const VERSION: &str = "secret_version";

pub struct SecretManager {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(SecretManager {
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

#[async_trait::async_trait]
impl ServiceFacade for SecretManager {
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
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = ["secret", "location_secret"]
                .iter()
                .any(|ty| self.generic.engine().get(&ctx.sandbox, ty, &name).is_some());
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Secret [{name}] not found."),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        if meta.name.contains("secrets.versions.") || meta.name.ends_with(".addVersion") {
            return self.version_op(ctx, meta.name, &input);
        }
        let deleting = meta.name.ends_with("secrets.delete");
        let out = self.generic.serve(ctx, meta, input.clone()).await?;
        if deleting && out.status < 300 {
            let engine = self.generic.engine();
            let secret = secret_name(&input);
            for v in engine.list(&ctx.sandbox, VERSION, &secret) {
                if v.parent == secret {
                    engine.delete(&ctx.sandbox, VERSION, &v.id);
                }
            }
        }
        Ok(out)
    }
}

fn secret_name(input: &OpInput) -> String {
    let p = |k| input.param(k).unwrap_or_default();
    match input.param("locationsId") {
        Some(l) => format!(
            "projects/{}/locations/{l}/secrets/{}",
            p("projectsId"),
            p("secretsId")
        ),
        None => format!("projects/{}/secrets/{}", p("projectsId"), p("secretsId")),
    }
}

fn not_found(what: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("{what} not found or has been destroyed."),
    )
    .with_code("NOT_FOUND")
}

fn view(body: &Value) -> Value {
    let mut v = body.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("payload");
    }
    v
}

impl SecretManager {
    fn version_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let secret = secret_name(input);
        let secret_ty = if input.param("locationsId").is_some() {
            "location_secret"
        } else {
            "secret"
        };
        if engine.get(sb, secret_ty, &secret).is_none() {
            return Err(not_found(&format!("Secret [{secret}]")));
        }
        let prefix = format!("{secret}/versions/");
        let mut versions: Vec<_> = engine
            .list(sb, VERSION, &secret)
            .into_iter()
            .filter(|r| r.parent == secret)
            .collect();
        versions.sort_by_key(|r| r.name.parse::<u64>().unwrap_or(0));
        let now = mcle_cloud_gcp::ts(self.host.clock.now());
        if op.ends_with(".addVersion") {
            let n = versions.len() + 1;
            let name = format!("{prefix}{n}");
            let data = input.body["payload"]["data"].clone();
            let body = json!({
                "name": name,
                "createTime": now,
                "state": "ENABLED",
                "replicationStatus": {"automatic": {}},
                "etag": format!("\"{}\"", self.host.ids.hex(12)),
                "clientSpecifiedPayloadChecksum": input.body["payload"].get("dataCrc32c").is_some(),
                "payload": {"data": data},
            });
            let t = CrudTarget {
                id: name.clone(),
                name: n.to_string(),
                parent: secret.clone(),
            };
            engine.create(sb, VERSION, &t, body.clone())?;
            return Ok(OpOutput::json(view(&body)));
        }
        if op.ends_with("versions.list") {
            let list: Vec<Value> = versions.iter().rev().map(|r| view(&r.body)).collect();
            let total = list.len();
            let mut out = json!({"totalSize": total});
            if total > 0 {
                out["versions"] = Value::Array(list);
            }
            return Ok(OpOutput::json(out));
        }
        let want = input.param("versionsId").unwrap_or_default();
        let rec = if want == "latest" {
            versions
                .iter()
                .rev()
                .find(|r| r.body["state"] == "ENABLED")
                .cloned()
        } else {
            versions.iter().find(|r| r.name == want).cloned()
        };
        let Some(rec) = rec else {
            return Err(not_found(&format!("Secret Version [{prefix}{want}]")));
        };
        let state = match op.rsplit('.').next().unwrap_or_default() {
            "get" => return Ok(OpOutput::json(view(&rec.body))),
            "access" => {
                if rec.body["state"] != "ENABLED" {
                    return Err(CloudError::new(
                        ErrorKind::InvalidArgument,
                        format!(
                            "Secret Version [{}] is in {} state.",
                            rec.id,
                            rec.body["state"].as_str().unwrap_or_default()
                        ),
                    )
                    .with_code("FAILED_PRECONDITION"));
                }
                return Ok(OpOutput::json(
                    json!({"name": rec.id, "payload": rec.body["payload"]}),
                ));
            }
            "enable" => "ENABLED",
            "disable" => "DISABLED",
            _ => "DESTROYED",
        };
        let mut body = rec.body.clone();
        body["state"] = json!(state);
        body["etag"] = json!(format!("\"{}\"", self.host.ids.hex(12)));
        if state == "DESTROYED" {
            body["destroyTime"] = json!(now);
            body.as_object_mut().map(|o| o.remove("payload"));
        }
        let body = engine.replace(sb, rec, body)?.body;
        Ok(OpOutput::json(view(&body)))
    }
}
