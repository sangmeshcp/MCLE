#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod series;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest, Store,
};
use serde_json::Value;
use std::sync::Arc;

/// Alert policies are generic CRUD; time series live in the telemetry engine and metric
/// descriptors in a store of their own, inferred for series written without one.
pub struct Monitoring {
    generic: GenericCrudFacade,
    telemetry: Telemetry,
    descriptors: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Monitoring {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        telemetry: Telemetry::new(host),
        descriptors: Store::new(host.state.clone(), "gcp-metric-descriptors"),
        host: host.clone(),
    })
}

#[async_trait::async_trait]
impl ServiceFacade for Monitoring {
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
        if meta.name.starts_with("projects.timeSeries.")
            || meta.name.starts_with("projects.metricDescriptors.")
            || meta
                .name
                .starts_with("projects.monitoredResourceDescriptors.")
        {
            return self.serve(ctx, meta.name, &input).map(OpOutput::json);
        }
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        self.generic.serve(ctx, meta, input).await
    }
}
