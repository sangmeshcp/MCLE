#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static KINDS: [Kind; 1] = [Kind::new(
    "ContainerRepository",
    "ContainerRepositories",
    "repositoryId",
    "containerrepo",
    "AVAILABLE",
)];

/// Container Registry repositories.
pub struct Artifacts {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Artifacts {
        ocids: Ocids::new(host),
    })
}

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    defaults(
        b,
        json!({"isPublic": false, "isImmutable": false, "readme": null, "imageCount": 0, "layerCount": 0, "layersSizeInBytes": 0, "billableSizeInGBs": 0}),
    );
    Ok(())
}

impl Artifacts {
    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        if op == "CreateContainerRepository" {
            self.ocids.refuse_duplicate(
                ctx,
                &KINDS[0],
                &input.body,
                "displayName",
                "compartmentId",
            )?;
        }
        self.ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("artifacts", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Artifacts {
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
        self.handle(ctx, meta.name, &input)
    }
}
