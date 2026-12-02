#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::principals::{instance_identity, COMPARTMENT_ID, INSTANCE_ID};
use mcle_cloud_oci::{DEFAULT_REGION, DEFAULT_TENANCY};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

pub struct Imds;

pub fn facade(_host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Imds)
}

fn text(data: impl Into<String>) -> OpOutput {
    OpOutput {
        status: 200,
        headers: vec![],
        body: Body::Text {
            content_type: "text/plain".into(),
            data: data.into(),
        },
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Imds {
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
        use gen::op::*;
        if input.header("authorization") != Some("Bearer Oracle") {
            return Err(CloudError::new(
                mcle_sdk::error::ErrorKind::Unauthenticated,
                "Missing required header: Authorization: Bearer Oracle",
            )
            .with_code("NotAuthenticated"));
        }
        let identity = || instance_identity(DEFAULT_TENANCY).map_err(CloudError::internal);
        Ok(match op {
            GET_INSTANCE => OpOutput::json(json!({
                "id": INSTANCE_ID,
                "compartmentId": COMPARTMENT_ID,
                "tenantId": DEFAULT_TENANCY,
                "displayName": "mcle",
                "region": "iad",
                "canonicalRegionName": DEFAULT_REGION,
                "availabilityDomain": "mcle:US-ASHBURN-AD-1",
                "shape": "VM.Standard.E4.Flex",
                "state": "Running",
            })),
            GET_REGION | GET_CANONICAL_REGION_NAME => text(DEFAULT_REGION),
            GET_LEAF_CERTIFICATE => text(identity()?.cert_pem.clone()),
            GET_LEAF_KEY => text(identity()?.key_pem.clone()),
            GET_INTERMEDIATE_CERTIFICATE => text(identity()?.intermediate_pem.clone()),
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}
