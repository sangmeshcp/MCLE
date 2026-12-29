#![forbid(unsafe_code)]

mod budgets;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::shaper::arm_id;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const BUDGET: &str = "budget";

/// Generic ARM CRUD, with budgets checked as `Budgets - Create Or Update` describes them.
pub struct Consumption {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Consumption {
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
impl ServiceFacade for Consumption {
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
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("consumption", meta.name))?;
        if binding.resource != BUDGET || binding.verb != CrudVerb::Upsert {
            return self.generic.serve_now(ctx, meta, input);
        }
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = arm_id(&input.path);
        let key = id.to_ascii_lowercase();
        if let Some(sent) = input.body["eTag"].as_str() {
            let current = engine.get(sb, BUDGET, &key);
            if current.is_some_and(|r| r.body["eTag"] != sent) {
                return Err(CloudError::new(
                    ErrorKind::Conflict,
                    "The eTag does not match the budget's current one.",
                )
                .with_status(412)
                .with_code("PreconditionFailed"));
            }
        }
        budgets::accept(&mut input.body, self.host.clock.now())?;
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if let Some(rec) = engine.get(sb, BUDGET, &key) {
            let mut body = rec.body.clone();
            if let Some(o) = body.as_object_mut() {
                // The API spells it `eTag`; what a budget has spent is nothing MCLE meters.
                if let Some(tag) = o.remove("etag") {
                    o.insert("eTag".into(), tag);
                }
                o["properties"]["currentSpend"] = json!({"amount": 0, "unit": "USD"});
            }
            let rec = engine.replace(sb, rec, body)?;
            out.body = Body::Json(rec.body);
        }
        Ok(out)
    }
}
