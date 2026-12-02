#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::principals::{security_token, INSTANCE_ID};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

pub struct Auth {
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Auth { host: host.clone() })
}

#[async_trait::async_trait]
impl ServiceFacade for Auth {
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
        if op != gen::op::FEDERATE_X509 {
            return Err(CloudError::not_implemented(&ctx.service, &ctx.op));
        }
        let (Some(_), Some(public_key)) =
            (input.body_str("certificate"), input.body_str("publicKey"))
        else {
            return Err(
                CloudError::invalid("certificate and publicKey are required")
                    .with_code("InvalidParameter"),
            );
        };
        // The request is signed with key id `{tenancy}/fed-x509/{fingerprint}`.
        let tenancy = ctx
            .principal
            .account
            .clone()
            .unwrap_or_else(|| mcle_cloud_oci::DEFAULT_TENANCY.into());
        let token = security_token(&self.host, &tenancy, INSTANCE_ID, "instance", public_key);
        Ok(OpOutput::json(json!({ "token": token })))
    }
}
