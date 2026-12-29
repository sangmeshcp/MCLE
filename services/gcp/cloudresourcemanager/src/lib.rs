#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod hierarchy;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Projects exist implicitly: any project id is ACTIVE, with a stable 12-digit number.
pub struct ResourceManager {
    host: Host,
    engine: CrudEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceManager {
        host: host.clone(),
        engine: CrudEngine::new(host),
    })
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ResourceManager {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if !meta.name.contains("projects.") {
            return self.hierarchy(ctx, meta.name, &input);
        }
        let id = input
            .param("projectId")
            .or(input.param("resource"))
            .or(input.param("projectsId"))
            .unwrap_or_default()
            .to_string();
        if let Some(out) = iam::serve_policy_op(
            &self.host,
            ctx,
            meta.name,
            &format!("projects/{id}"),
            &input,
        ) {
            return out;
        }
        let number = iam::register_project(&self.host, &ctx.sandbox, &id);
        Ok(OpOutput::json(match meta.name {
            "projects.get" => json!({
                "projectNumber": number, "projectId": id, "lifecycleState": "ACTIVE", "name": id,
                "createTime": "2024-01-01T00:00:00Z",
            }),
            "v3.projects.get" => json!({
                "name": format!("projects/{number}"), "projectId": id, "state": "ACTIVE", "displayName": id,
                "createTime": "2024-01-01T00:00:00Z", "etag": "W/\"mcle\"",
            }),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }))
    }
}
