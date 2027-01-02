#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod series;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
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

/// One page of a list response: `pageSize` (default 100) items from the offset in `pageToken`.
fn paginate(out: &mut OpOutput, input: &OpInput, field: &str) {
    let Body::Json(v) = &mut out.body else { return };
    let Some(items) = v[field].as_array().cloned() else {
        return;
    };
    let size = input
        .query("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100);
    let start = input
        .query("pageToken")
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = start.saturating_add(size).min(items.len());
    v[field] = Value::Array(items[start..end].to_vec());
    if end < items.len() {
        v["nextPageToken"] = Value::String(end.to_string());
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        mcle_cloud_gcp::refuse_dry_run(&input)?;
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
        let required = match meta.name {
            "projects.alertPolicies.create" => Some("displayName"),
            "projects.notificationChannels.create" => Some("type"),
            "projects.uptimeCheckConfigs.create" | "projects.groups.create" => Some("displayName"),
            _ => None,
        };
        if let Some(field) = required {
            if input.body[field]
                .as_str()
                .is_none_or(|v| v.trim().is_empty())
            {
                return Err(CloudError::new(
                    ErrorKind::InvalidArgument,
                    format!("The field '{field}' is required."),
                )
                .with_code("INVALID_ARGUMENT"));
            }
        }
        if meta.name == "services.serviceLevelObjectives.create" {
            let service = format!(
                "projects/{}/services/{}",
                input.param("projectsId").unwrap_or_default(),
                input.param("servicesId").unwrap_or_default()
            );
            if self
                .generic
                .engine()
                .get(&ctx.sandbox, "monitored_service", &service)
                .is_none()
            {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{service}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
        }
        let page = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match meta.name {
            "projects.alertPolicies.list" => paginate(&mut out, &page, "alertPolicies"),
            "projects.notificationChannels.list" => {
                paginate(&mut out, &page, "notificationChannels");
            }
            "projects.uptimeCheckConfigs.list" => paginate(&mut out, &page, "uptimeCheckConfigs"),
            "projects.snoozes.list" => paginate(&mut out, &page, "snoozes"),
            "services.list" => paginate(&mut out, &page, "services"),
            "services.serviceLevelObjectives.list" => {
                paginate(&mut out, &page, "serviceLevelObjectives")
            }
            _ => {}
        }
        Ok(out)
    }
}
