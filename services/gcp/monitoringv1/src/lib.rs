#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::emulator::Records;
use mcle_cloud_gcp::lists;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const DASHBOARD: &str = "monitoring_dashboard";
const LAYOUTS: [&str; 4] = ["gridLayout", "mosaicLayout", "rowLayout", "columnLayout"];

pub struct Dashboards {
    host: Host,
    records: Records,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Dashboards {
        host: host.clone(),
        records: Records(CrudEngine::new(host)),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message)
}

fn check(body: &Value) -> Result<(), CloudError> {
    if body["displayName"].as_str().is_none_or(str::is_empty) {
        return Err(invalid("Field displayName is required."));
    }
    if LAYOUTS.iter().filter(|l| !body[**l].is_null()).count() > 1 {
        return Err(invalid("A dashboard has one layout."));
    }
    Ok(())
}

impl Dashboards {
    fn etag(&self) -> Value {
        json!(self.host.ids.hex(16))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let parent = format!("projects/{}", input.param("projectsId").unwrap_or_default());
        let name = format!(
            "{parent}/dashboards/{}",
            input.param("dashboardsId").unwrap_or_default()
        );
        let dry = input.query("validateOnly") == Some("true");
        let body = &input.body;
        Ok(OpOutput::json(match op {
            "projects.dashboards.create" => {
                check(body)?;
                let name = match body["name"].as_str().filter(|n| !n.is_empty()) {
                    Some(given) => {
                        let prefix = format!("{parent}/dashboards/");
                        let id = given.strip_prefix(&prefix).unwrap_or_default();
                        if id.is_empty() || id.contains('/') {
                            return Err(invalid(format!("Invalid dashboard name {given:?}.")));
                        }
                        given.to_string()
                    }
                    None => format!("{parent}/dashboards/{}", self.host.ids.uuid()),
                };
                let mut record = body.clone();
                record["name"] = json!(name);
                record["etag"] = self.etag();
                if dry {
                    record
                } else {
                    self.records
                        .insert(sb, DASHBOARD, "Dashboard", &parent, &name, record)?
                }
            }
            "projects.dashboards.get" => self.records.get(sb, DASHBOARD, "Dashboard", &name)?.body,
            "projects.dashboards.list" => {
                let all = self
                    .records
                    .children(sb, DASHBOARD, &parent)
                    .into_iter()
                    .map(|r| r.body)
                    .collect();
                lists::page(input, "dashboards", all)?
            }
            "projects.dashboards.patch" => {
                let rec = self.records.get(sb, DASHBOARD, "Dashboard", &name)?;
                check(body)?;
                if let Some(sent) = body["etag"].as_str().filter(|e| !e.is_empty()) {
                    if rec.body["etag"] != json!(sent) {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            "The dashboard was changed since this etag was read.",
                        )
                        .with_code("ABORTED"));
                    }
                }
                // The request replaces the dashboard.
                let mut record = body.clone();
                record["name"] = json!(name);
                record["etag"] = self.etag();
                if dry {
                    record
                } else {
                    self.records.0.replace(sb, rec, record)?.body
                }
            }
            "projects.dashboards.delete" => {
                self.records.get(sb, DASHBOARD, "Dashboard", &name)?;
                self.records.0.delete(sb, DASHBOARD, &name);
                json!({})
            }
            _ => return Err(CloudError::not_implemented("monitoringv1", op)),
        }))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Dashboards {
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
        self.handle(ctx, meta.name, &input)
    }
}
