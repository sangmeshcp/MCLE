#![forbid(unsafe_code)]
//! API Keys. API Gateway reads the records to check the keys of its callers.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use async_trait::async_trait;
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

struct ApiKeys {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ApiKeys {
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

fn check_restrictions(body: &Value) -> Result<(), CloudError> {
    match body["restrictions"].as_object() {
        Some(r) if r.keys().any(|k| k != "apiTargets") => Err(CloudError::invalid(
            "MCLE enforces only restrictions.apiTargets; remove the other restrictions",
        )),
        _ => Ok(()),
    }
}

/// `keyString` is returned by the create operation and `getKeyString`, never by reads.
fn hide(body: &mut Value) {
    if let Some(o) = body.as_object_mut() {
        o.remove("keyString");
    }
}

impl ApiKeys {
    fn keys(&self, engine: &CrudEngine, ctx: &RequestContext) -> Vec<mcle_sdk::CrudRecord> {
        engine.list(&ctx.sandbox, "key", "")
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait]
impl ServiceFacade for ApiKeys {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let engine = self.generic.engine();
        match meta.name {
            "projects.locations.keys.create" => {
                if input.param("locationsId") != Some("global") {
                    return Err(CloudError::invalid("API keys are created in `global`"));
                }
                if !input.body.is_object() {
                    input.body = json!({});
                }
                check_restrictions(&input.body)?;
                input.body["keyString"] = json!(format!("AIzaSy{}", self.host.ids.hex(17)));
                input.body["uid"] = json!(self.host.ids.uuid().to_string());
                input.body["updateTime"] = json!(mcle_cloud_gcp::ts(self.host.clock.now()));
                self.generic.serve_now(ctx, meta, input)
            }
            "projects.locations.keys.patch" => {
                check_restrictions(&input.body)?;
                if let Some(o) = input.body.as_object_mut() {
                    o.remove("keyString");
                }
                let mut out = self.generic.serve_now(ctx, meta, input)?;
                if let mcle_sdk::Body::Json(v) = &mut out.body {
                    hide(&mut v["response"]);
                }
                Ok(out)
            }
            "projects.locations.keys.get" | "projects.locations.keys.list" => {
                let mut out = self.generic.serve_now(ctx, meta, input)?;
                if let mcle_sdk::Body::Json(v) = &mut out.body {
                    hide(v);
                    v["keys"]
                        .as_array_mut()
                        .into_iter()
                        .flatten()
                        .for_each(hide);
                    if v["keys"].is_null() {
                        if let Some(o) = v.as_object_mut() {
                            o.remove("keys");
                        }
                    }
                }
                Ok(out)
            }
            "projects.locations.keys.getKeyString" => {
                let name = format!(
                    "projects/{}/locations/{}/keys/{}",
                    input.param("projectsId").unwrap_or_default(),
                    input.param("locationsId").unwrap_or_default(),
                    input.param("keysId").unwrap_or_default()
                );
                let rec = engine
                    .get(&ctx.sandbox, "key", &name)
                    .ok_or_else(|| CloudError::not_found(format!("Key [{name}] was not found.")))?;
                Ok(OpOutput::json(json!({"keyString": rec.body["keyString"]})))
            }
            "keys.lookupKey" => {
                let asked = mcle_cloud_gcp::query(&input, "keyString").unwrap_or_default();
                let rec = self
                    .keys(engine, ctx)
                    .into_iter()
                    .find(|r| r.body["keyString"] == asked)
                    .ok_or_else(|| CloudError::not_found("No key matches the key string."))?;
                let parent = rec.id.split("/keys/").next().unwrap_or_default();
                Ok(OpOutput::json(json!({"name": rec.id, "parent": parent})))
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}
