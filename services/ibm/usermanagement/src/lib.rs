#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_ibm::access::not_found;
use mcle_sdk::{
    CloudAdapter, CloudError, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Users of an account. MCLE has no invited users: callers authenticate with API keys of
/// service IDs and trusted profiles, so the user list is empty.
pub struct UserManagement;

pub fn facade(_host: &mcle_sdk::Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(UserManagement)
}

#[async_trait::async_trait]
impl ServiceFacade for UserManagement {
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
        _ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        match meta.name {
            "list_users" => Ok(OpOutput::json(json!({
                "total_results": 0, "limit": 100, "first_url": null, "next_url": null, "resources": []
            }))),
            _ => Err(not_found("User", input.param("iam_id").unwrap_or_default())),
        }
    }
}
