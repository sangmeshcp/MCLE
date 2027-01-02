#![forbid(unsafe_code)]
//! Google Batch: jobs whose tasks run as containers on the compute engine. There are no VMs.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

mod run;
mod spec;

use mcle_cloud_gcp::aip::{self, exists, invalid, not_found, precondition, Kind, Records, Rules};
use mcle_cloud_gcp::{lists, query, ts};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

const PACKAGE: &str = "google.cloud.batch.v1";

static JOB: Kind = Kind {
    collection: "jobs",
    id_query: "jobId",
    lro: Some("Job"),
    output_only: &["uid", "status", "createTime", "updateTime"],
    immutable: &[],
    timestamps: false,
};

static TASK: Kind = Kind {
    collection: "tasks",
    id_query: "",
    lro: None,
    output_only: &[],
    immutable: &[],
    timestamps: false,
};

pub(crate) struct Batch {
    pub host: Host,
    pub jobs: Records,
    pub tasks: Records,
    /// Jobs that have a task following them.
    pub driven: Mutex<BTreeSet<(SandboxId, String)>>,
    /// Whether records from before a restart have been looked at.
    resumed: Store<Value>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Batch {
        host: host.clone(),
        jobs: Records::new(host, "gcp-batch", "gcp-batch-operations", PACKAGE),
        tasks: Records::new(host, "gcp-batch-tasks", "gcp-batch-operations", PACKAGE),
        driven: Mutex::default(),
        resumed: Store::new(host.state.clone(), "gcp-batch"),
    })))
}

/// A job as the API shows it: members starting with `_` are MCLE's own.
fn view(mut job: Value) -> Value {
    if let Some(o) = job.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    job
}

struct Reading;

impl Rules for Reading {
    fn view(&self, _ctx: &RequestContext, _kind: &Kind, body: &mut Value) {
        *body = view(body.take());
    }

    fn stored_parent<'a>(&self, parent: &'a str) -> &'a str {
        // `jobs/j/taskGroups/group0` is part of the job.
        parent.split("/taskGroups/").next().unwrap_or(parent)
    }
}

struct Service(Arc<Batch>);

impl Batch {
    fn create(
        self: &Arc<Self>,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let parent = aip::name_of("projects.locations.jobs.create", input);
        let id = query(input, "jobId")
            .filter(|i| !i.is_empty())
            .map_or_else(|| format!("job-{}", self.host.ids.hex(12)), str::to_string);
        aip::check_id(&id)?;
        let name = format!("{parent}/jobs/{id}");
        let request = query(input, "requestId").unwrap_or_default();
        let mut job = input.body.clone();
        if !job.is_object() {
            return Err(invalid("The request body must be an object."));
        }
        spec::check(&job)?;
        let _guard = self.jobs.lock();
        if let Some(old) = self.jobs.get(sb, &name) {
            return match !request.is_empty() && old["_requestId"] == request {
                true => Ok(view(old)),
                false => Err(exists(&name)),
            };
        }
        if !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        mcle_engine_compute::check(&spec::workload(sb, &name, &job, 0, 0))?;
        let now = ts(self.host.clock.now());
        job["name"] = json!(name);
        job["uid"] = json!(format!("{id}-{}", self.host.ids.hex(8)));
        job["createTime"] = json!(now);
        job["updateTime"] = json!(now);
        job["_requestId"] = json!(request);
        job["status"] = json!({"state": "QUEUED", "statusEvents": [
            {"type": "STATUS_CHANGED", "description": "Job state is set to QUEUED.", "eventTime": now}
        ], "runDuration": "0s"});
        let count = spec::task_count(&job);
        job["status"]["taskGroups"] = json!({"group0": {"counts": {"PENDING": count.to_string()}}});
        job["taskGroups"][0]["name"] = json!(format!("{name}/taskGroups/group0"));
        for index in 0..count {
            let task = format!("{name}/taskGroups/group0/tasks/{index}");
            self.tasks.put(
                sb,
                &task,
                &json!({"name": task, "status": {"state": "PENDING", "statusEvents": []}}),
            )?;
        }
        self.jobs.put(sb, &name, &job)?;
        self.drive(sb.clone(), name);
        Ok(view(job))
    }

    async fn remove_workloads(&self, sb: &SandboxId, keys: Vec<String>) {
        let compute = Compute::of(&self.host);
        for key in keys {
            compute.delete(sb, &key).await;
        }
    }

    fn cancel(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(Value, Vec<String>), CloudError> {
        let sb = &ctx.sandbox;
        let name = aip::name_of("projects.locations.jobs.cancel", input);
        let _guard = self.jobs.lock();
        let mut job = self.jobs.require(sb, &name)?;
        if run::finished(&job) {
            return Err(precondition("The job has already finished."));
        }
        let running = self.stop_tasks(sb, &name, &job)?;
        self.set_state(&mut job, "CANCELLED");
        self.count(sb, &name, &mut job);
        self.jobs.put(sb, &name, &job)?;
        let done = self.jobs.operation(
            sb,
            &name,
            "cancel",
            json!({"@type": format!("type.googleapis.com/{PACKAGE}.CancelJobResponse")}),
        )?;
        Ok((done, running))
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(Value, Vec<String>), CloudError> {
        let sb = &ctx.sandbox;
        let name = aip::name_of("projects.locations.jobs.delete", input);
        let _guard = self.jobs.lock();
        let job = self.jobs.require(sb, &name)?;
        let running = self.stop_tasks(sb, &name, &job)?;
        for (task, _) in self
            .tasks
            .list(sb, &format!("{name}/taskGroups/group0/tasks"))
        {
            self.tasks.remove(sb, &task);
        }
        self.jobs.remove(sb, &name);
        let done = self.jobs.operation(
            sb,
            &name,
            "delete",
            json!({"@type": "type.googleapis.com/google.protobuf.Empty"}),
        )?;
        Ok((done, running))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Service {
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
        let batch = &self.0;
        for sb in sandboxes {
            for (name, job) in batch.resumed.list(sb, "projects/") {
                if !run::finished(&job) && tokio::runtime::Handle::try_current().is_ok() {
                    batch.drive(sb.clone(), name);
                }
            }
        }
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
        let s = &self.0;
        let out = match meta.name {
            "projects.locations.jobs.create" => s.create(ctx, &input)?,
            n @ ("projects.locations.jobs.cancel" | "projects.locations.jobs.delete") => {
                let (done, running) = match n.ends_with(".cancel") {
                    true => s.cancel(ctx, &input)?,
                    false => s.delete(ctx, &input)?,
                };
                s.remove_workloads(&ctx.sandbox, running).await;
                done
            }
            n @ ("projects.locations.jobs.get" | "projects.locations.jobs.list") => {
                return s.jobs.serve(ctx, n, &input, &JOB, &Reading);
            }
            n @ "projects.locations.jobs.taskGroups.tasks.get" => {
                return s.tasks.serve(ctx, n, &input, &TASK, &Reading);
            }
            "projects.locations.jobs.taskGroups.tasks.list" => {
                // The name `tasks.get` would have, up to the job.
                let full = aip::name_of("projects.locations.jobs.taskGroups.tasks.get", &input);
                let job = full
                    .split("/taskGroups/")
                    .next()
                    .unwrap_or_default()
                    .to_string();
                s.jobs.require(&ctx.sandbox, &job)?;
                if input.param("taskGroupsId") != Some("group0") {
                    return Err(not_found(&job));
                }
                let mut tasks = s
                    .tasks
                    .list(&ctx.sandbox, &format!("{job}/taskGroups/group0/tasks"));
                tasks.sort_by_key(|(name, _)| run::index(name));
                lists::page(&input, "tasks", tasks.into_iter().map(|(_, t)| t).collect())?
            }
            n if n.starts_with("projects.locations.operations.") => {
                return s.jobs.operations_op(ctx, n, &input);
            }
            name => return Err(CloudError::not_implemented("batch", name)),
        };
        Ok(OpOutput::json(out))
    }
}
