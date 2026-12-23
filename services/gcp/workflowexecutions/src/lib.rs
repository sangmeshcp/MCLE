#![forbid(unsafe_code)]
//! Workflow executions on the workflow engine.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;
mod tasks;

use async_trait::async_trait;
use mcle_cloud_gcp::{flows, ts};
use mcle_engine_crud::CrudEngine;
use mcle_engine_workflow::{
    Execution, Limits, StartError, StartRequest, Status, WorkflowEngine, WorkflowError,
};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest, DEPTH_HEADER,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// GCP's cap on an argument and on each variable's data.
const MAX_PAYLOAD: usize = 512 * 1024;

struct Executions {
    host: Host,
    crud: CrudEngine,
    engine: WorkflowEngine,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let limits = Limits {
        payload: MAX_PAYLOAD,
        events: 100_000,
        // Step history is not kept, so only the step count bounds a loop.
        history_bytes: usize::MAX,
        ..Limits::default()
    };
    Arc::new(Executions {
        host: host.clone(),
        crud: CrudEngine::new(host),
        engine: WorkflowEngine::new(
            host,
            "gcp",
            Arc::new(flows::Dialect),
            Arc::new(tasks::Runner { host: host.clone() }),
            limits,
        ),
    })
}

fn millis(ms: i64) -> String {
    let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000);
    ts(t.unwrap_or(time::OffsetDateTime::UNIX_EPOCH))
}

fn render(x: &Execution, now_ms: i64, full: bool) -> Value {
    let state = match x.status {
        Status::Running => "ACTIVE",
        Status::Succeeded => "SUCCEEDED",
        Status::Failed | Status::TimedOut => "FAILED",
        Status::Aborted => "CANCELLED",
    };
    let elapsed = (x.stop_ms.unwrap_or(now_ms) - x.info.start_ms).max(0);
    let mut out = json!({
        "name": x.info.id,
        "state": state,
        "createTime": millis(x.info.start_ms),
        "startTime": millis(x.info.start_ms),
        "duration": format!("{}.{:03}s", elapsed / 1000, elapsed % 1000),
        "workflowRevisionId": x.info.meta["revision"],
    });
    if let Some(stop) = x.stop_ms {
        out["endTime"] = json!(millis(stop));
    }
    for k in ["labels", "callLogLevel"] {
        if !x.info.meta[k].is_null() {
            out[k] = x.info.meta[k].clone();
        }
    }
    if !full {
        return out;
    }
    if let Some(a) = x.info.meta["argument"].as_str() {
        out["argument"] = json!(a);
    }
    match x.status {
        Status::Succeeded => out["result"] = json!(x.output.to_string()),
        Status::Failed | Status::TimedOut => {
            let payload = x.error.as_ref().map(|e| match &e.value {
                Value::Null => json!({ "message": e.cause, "tags": [e.error] }),
                v => v.clone(),
            });
            out["error"] = json!({
                "payload": payload.unwrap_or_default().to_string(),
                "context": x.error.as_ref().map(|e| e.cause.clone()),
                "stackTrace": { "elements": [] },
            });
        }
        _ => {}
    }
    out
}

fn not_found(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Requested entity was not found: {name}"),
    )
}

impl Executions {
    fn create(
        &self,
        ctx: &RequestContext,
        workflow: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let record = self
            .crud
            .get(&ctx.sandbox, "workflow", workflow)
            .ok_or_else(|| not_found(workflow))?;
        let text = |k: &str| record.body[k].as_str().unwrap_or_default();
        let program = flows::compile(text("sourceContents"))
            .map_err(|e| CloudError::invalid(format!("MCLE: {e}")))?;
        let argument = input.body["argument"].as_str().filter(|a| !a.is_empty());
        let parsed = match argument {
            Some(a) => serde_json::from_str(a)
                .map_err(|e| CloudError::invalid(format!("Argument is not valid JSON: {e}")))?,
            None => Value::Null,
        };
        let id = self.host.ids.uuid().to_string();
        let name = format!("{workflow}/executions/{id}");
        let revision = text("revisionId").to_string();
        let depth = input
            .header(DEPTH_HEADER)
            .and_then(|d| d.parse().ok())
            .unwrap_or(0);
        let request = StartRequest {
            id: name,
            name: id.clone(),
            program,
            input: parsed,
            role: text("serviceAccount")
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string(),
            depth,
            meta: json!({
                "argument": argument,
                "revision": revision,
                "labels": input.body["labels"],
                "callLogLevel": input.body["callLogLevel"],
                "base": ctx.public_base_url,
                "env": environment(&record.body, workflow, &revision, &id),
            }),
            record_history: false,
        };
        let x = self
            .engine
            .start(&ctx.sandbox, request)
            .map_err(|e| match e {
                StartError::InputTooLarge => CloudError::invalid(
                    "Argument exceeds the size limit of 512 KB or is nested too deeply",
                ),
                StartError::TooManyRunning => {
                    CloudError::new(ErrorKind::Throttled, "Too many executions are running")
                }
                StartError::AlreadyExists => CloudError::already_exists("the execution exists"),
            })?;
        Ok(OpOutput::json(render(&x, self.now_ms(), true)))
    }

    fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    fn find(&self, sb: &SandboxId, name: &str) -> Result<Execution, CloudError> {
        self.engine.get(sb, name).ok_or_else(|| not_found(name))
    }

    fn list(&self, ctx: &RequestContext, workflow: &str, input: &OpInput) -> OpOutput {
        let prefix = format!("{workflow}/executions/");
        let mut all = self.engine.list(&ctx.sandbox);
        all.retain(|x| x.info.id.starts_with(&prefix));
        all.sort_by(|a, b| (b.info.start_ms, &b.info.id).cmp(&(a.info.start_ms, &a.info.id)));
        let number = |k| {
            mcle_cloud_gcp::query(input, k)
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| *n > 0)
        };
        let from = number("pageToken").unwrap_or(0);
        let size = number("pageSize").unwrap_or(100).min(1000);
        let full = mcle_cloud_gcp::query(input, "view") == Some("FULL");
        let page: Vec<Value> = all
            .iter()
            .skip(from)
            .take(size)
            .map(|x| render(x, self.now_ms(), full))
            .collect();
        let mut out = Map::new();
        out.insert("executions".into(), Value::Array(page));
        if from.saturating_add(size) < all.len() {
            out.insert("nextPageToken".into(), json!((from + size).to_string()));
        }
        OpOutput::json(Value::Object(out))
    }
}

/// What `sys.get_env` reads: the workflow's variables and the built-in ones.
fn environment(workflow: &Value, name: &str, revision: &str, execution: &str) -> Value {
    let mut env = workflow["userEnvVars"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut parts = name.split('/').skip(1).step_by(2);
    let mut part = || parts.next().unwrap_or_default().to_string();
    let (project, location, id) = (part(), part(), part());
    for (k, v) in [
        ("PROJECT_ID", project),
        ("LOCATION", location),
        ("WORKFLOW_ID", id),
        ("WORKFLOW_REVISION_ID", revision.to_string()),
        ("WORKFLOW_EXECUTION_ID", execution.to_string()),
    ] {
        env.insert(format!("GOOGLE_CLOUD_{k}"), json!(v));
    }
    Value::Object(env)
}

#[async_trait]
impl ServiceFacade for Executions {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn restored(&self, sandboxes: &[SandboxId]) {
        self.engine.restart(sandboxes);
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
        let part = |k: &str| input.param(k).unwrap_or_default();
        let workflow = format!(
            "projects/{}/locations/{}/workflows/{}",
            part("projectsId"),
            part("locationsId"),
            part("workflowsId")
        );
        let execution = format!("{workflow}/executions/{}", part("executionsId"));
        match meta.name.rsplit('.').next().unwrap_or_default() {
            "create" => self.create(ctx, &workflow, &input),
            "list" => Ok(self.list(ctx, &workflow, &input)),
            "get" => Ok(OpOutput::json(render(
                &self.find(&ctx.sandbox, &execution)?,
                self.now_ms(),
                mcle_cloud_gcp::query(&input, "view") != Some("BASIC"),
            ))),
            "cancel" => {
                self.find(&ctx.sandbox, &execution)?;
                let why = WorkflowError::new("Cancelled", "the execution was cancelled");
                self.engine.stop(&ctx.sandbox, &execution, why);
                let x = self.find(&ctx.sandbox, &execution)?;
                Ok(OpOutput::json(render(&x, self.now_ms(), true)))
            }
            other => Err(CloudError::not_implemented("workflowexecutions", other)),
        }
    }
}
