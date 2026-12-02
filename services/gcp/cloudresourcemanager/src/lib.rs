#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::iam;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Projects exist implicitly: any project id is ACTIVE, with a stable 12-digit number.
pub struct ResourceManager {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ResourceManager { host: host.clone() })
}

fn project_number(id: &str) -> String {
    let h = id.bytes().fold(1_469_598_103_934_665_603u64, |h, b| {
        (h ^ b as u64).wrapping_mul(1_099_511_628_211)
    });
    format!("{:012}", h % 1_000_000_000_000)
}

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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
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
        let number = project_number(&id);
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
