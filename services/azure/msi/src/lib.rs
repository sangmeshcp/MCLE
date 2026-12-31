#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_cloud_azure::{principal_ids, tokens, DEFAULT_TENANT};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Generic ARM CRUD; a new user-assigned identity gets its principal, client and tenant ids.
pub struct Msi {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Msi {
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

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Msi {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn restored(&self, sandboxes: &[SandboxId]) {
        principal_ids::upgrade(&self.host, sandboxes);
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("msi", meta.name))?;
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let previous = engine.get(sb, binding.resource, &id.to_ascii_lowercase());
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            ("user_assigned_identity", CrudVerb::Upsert | CrudVerb::Update) => {
                // Ids are fixed at creation; a replacing PUT keeps them.
                let ids = |k: &str| {
                    previous
                        .as_ref()
                        .and_then(|p| p.body["properties"][k].as_str().map(String::from))
                        .unwrap_or_else(|| self.host.ids.uuid().to_string())
                };
                if let Some(rec) = engine.get(sb, binding.resource, &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    let p = &mut body["properties"];
                    if !p["clientId"].is_string() {
                        p["clientId"] = Value::String(ids("clientId"));
                    }
                    // The object id that the identity's tokens carry: role assignments name it.
                    let principal = tokens::object_id(p["clientId"].as_str().unwrap_or_default());
                    p["principalId"] = Value::String(principal);
                    p["tenantId"] = json!(DEFAULT_TENANT);
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
            }
            ("user_assigned_identity", CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
