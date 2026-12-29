#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod tasks;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::SandboxId;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

/// Queues are CRUD records; tasks are kept by name and pushed to their HTTP targets.
pub struct CloudTasks {
    generic: GenericCrudFacade,
    tasks: tasks::Tasks,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(CloudTasks {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        tasks: tasks::Tasks::new(host),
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
    v[field] = serde_json::Value::Array(items[start..end].to_vec());
    if end < items.len() {
        v["nextPageToken"] = serde_json::Value::String(end.to_string());
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ServiceFacade for CloudTasks {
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
        self.tasks.restart(sandboxes);
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = turn();
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        // Stored tasks outlive the process that was dispatching them. Creation is left out:
        // it dispatches its own task, and bulk creation should not rescan every time.
        if !meta.name.ends_with(".tasks.create") {
            self.tasks.resume(&ctx.sandbox);
        }
        if meta.name.contains(".tasks.") {
            let name = iam::resource_name(&input);
            return self
                .tasks
                .task_op(ctx, meta.name, &name, &input)
                .map(OpOutput::json);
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
        let action = meta.name.rsplit('.').next().unwrap_or_default();
        if meta.crud.is_none()
            && !meta.name.ends_with("IamPolicy")
            && !meta.name.ends_with("Permissions")
        {
            let name = iam::resource_name(&input);
            let get = gen::OPS
                .iter()
                .find(|o| o.name == "projects.locations.queues.get")
                .ok_or_else(|| CloudError::internal("get op"))?;
            let ty = get.crud.map(|c| c.resource).unwrap_or_default();
            let engine = self.generic.engine();
            let rec = engine.get(&ctx.sandbox, ty, &name).ok_or_else(|| {
                CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND")
            })?;
            let mut body = rec.body.clone();
            match action {
                "pause" => body["state"] = json!("PAUSED"),
                "resume" => body["state"] = json!("RUNNING"),
                "purge" => {
                    body["purgeTime"] = json!(mcle_cloud_gcp::ts(self.host.clock.now()));
                    self.tasks.purge(&ctx.sandbox, &name);
                }
                _ => return Err(CloudError::not_implemented("cloudtasks", meta.name)),
            }
            engine.replace(&ctx.sandbox, rec, body)?;
            return self.generic.serve_now(ctx, get, input);
        }
        let name = iam::resource_name(&input);
        let page = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if meta.name == "projects.locations.queues.list" {
            paginate(&mut out, &page, "queues");
        }
        if meta.name == "projects.locations.queues.delete" {
            self.tasks.purge(&ctx.sandbox, &name);
        }
        Ok(out)
    }
}
