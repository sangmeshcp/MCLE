#![forbid(unsafe_code)]
//! Workflow definitions. The source is compiled at deployment so that anything unsupported is
//! refused then; `workflowexecutions` runs it.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use async_trait::async_trait;
use mcle_cloud_gcp::{flows, ts, DEFAULT_PROJECT};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

struct Workflows {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Workflows {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

fn check_source(source: &str) -> Result<(), CloudError> {
    flows::compile(source)
        .map(drop)
        .map_err(|e| CloudError::invalid(format!("Failed to deploy workflow: {e}")))
}

fn check_id(id: &str) -> Result<(), CloudError> {
    let ok = id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then_some(())
        .ok_or_else(|| CloudError::invalid(format!("Invalid workflow ID: {id:?}")))
}

impl Workflows {
    fn revision(&self, number: u64) -> String {
        format!("{number:06}-{}", self.host.ids.hex(3))
    }

    fn prepare(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        let now = ts(self.host.clock.now());
        match op {
            "projects.locations.workflows.create" => {
                check_id(mcle_cloud_gcp::query(input, "workflowId").unwrap_or_default())?;
                let project = input
                    .param("projectsId")
                    .unwrap_or(DEFAULT_PROJECT)
                    .to_string();
                let body = input
                    .body
                    .as_object_mut()
                    .ok_or_else(|| CloudError::invalid("a workflow is required"))?;
                let source = body.get("sourceContents").and_then(Value::as_str);
                check_source(
                    source.ok_or_else(|| {
                        CloudError::invalid("workflow.source_contents is required")
                    })?,
                )?;
                let account = body.entry("serviceAccount").or_insert(Value::Null);
                if account.as_str().is_none_or(str::is_empty) {
                    *account = json!(format!(
                        "projects/{project}/serviceAccounts/default@{project}.iam.gserviceaccount.com"
                    ));
                }
                body.insert("state".into(), json!("ACTIVE"));
                body.insert("revisionId".into(), json!(self.revision(1)));
                body.insert("revisionCreateTime".into(), json!(now));
                body.insert("updateTime".into(), json!(now));
            }
            "projects.locations.workflows.patch" => {
                if let Some(source) = input.body["sourceContents"].as_str() {
                    check_source(source)?;
                }
                let id = format!(
                    "projects/{}/locations/{}/workflows/{}",
                    input.param("projectsId").unwrap_or_default(),
                    input.param("locationsId").unwrap_or_default(),
                    input.param("workflowsId").unwrap_or_default()
                );
                let Some(existing) = self.generic.engine().get(&ctx.sandbox, "workflow", &id)
                else {
                    return Ok(());
                };
                let changed = ["sourceContents", "serviceAccount"].iter().any(|k| {
                    input.body[*k]
                        .as_str()
                        .is_some_and(|v| !v.is_empty() && existing.body[*k] != v)
                });
                let revision = existing.body["revisionId"]
                    .as_str()
                    .and_then(|r| r.split('-').next()?.parse::<u64>().ok())
                    .unwrap_or(1);
                let mask = input.query.iter_mut().find(|(k, _)| k == "updateMask");
                if let Some((_, mask)) = mask {
                    mask.push_str(",updateTime");
                    if changed {
                        mask.push_str(",revisionId,revisionCreateTime");
                    }
                }
                let Some(body) = input.body.as_object_mut() else {
                    return Ok(());
                };
                body.insert("updateTime".into(), json!(now));
                if changed {
                    body.insert("revisionId".into(), json!(self.revision(revision + 1)));
                    body.insert("revisionCreateTime".into(), json!(now));
                } else {
                    body.remove("revisionId");
                }
            }
            _ => {}
        }
        Ok(())
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait]
impl ServiceFacade for Workflows {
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
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.prepare(ctx, meta.name, &mut input)?;
        self.generic.serve_now(ctx, meta, input)
    }
}
