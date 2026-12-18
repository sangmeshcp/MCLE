#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod entries;
pub mod filter;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use std::sync::Arc;

const METRIC: &str = "metric";

/// Sinks and log-based metrics are generic CRUD; entries live in the telemetry engine, one
/// group per log and one stream per monitored resource type.
pub struct Logging {
    generic: GenericCrudFacade,
    telemetry: Telemetry,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Logging {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        telemetry: Telemetry::new(host),
        host: host.clone(),
    })
}

#[async_trait::async_trait]
impl ServiceFacade for Logging {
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
        if matches!(
            meta.name,
            "entries.write" | "entries.list" | "projects.logs.list" | "projects.logs.delete"
        ) {
            return self.entries(ctx, meta.name, &input).map(OpOutput::json);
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
        let needs_destination = meta.name == "projects.sinks.create"
            || (meta.name == "projects.sinks.update"
                && mcle_cloud_gcp::query(&input, "updateMask").is_none());
        if needs_destination
            && input.body["destination"]
                .as_str()
                .is_none_or(|d| d.trim().is_empty())
        {
            return Err(CloudError::new(
                ErrorKind::InvalidArgument,
                "Sink must have a destination",
            )
            .with_code("INVALID_ARGUMENT"));
        }
        self.generic.serve(ctx, meta, input).await
    }
}
