//! Apps and job runs in containers, where a container engine is configured.

use crate::stores;
use crate::{bad, strip, CodeEngine, Req, APP, JOB};
use mcle_cloud_ibm::records::{self, conflict, Kind};
use mcle_engine_compute::{app, Compute, ComputeEngine, Restart, WorkloadSpec, MAX_JOB_TASKS};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId, Store};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) static JOB_RUN: Kind = Kind::new("codeengine.jobrun", "Job run");

fn set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// IBM Container Registry, whose repositories MCLE's registry holds.
fn icr(host: &str) -> bool {
    host == "icr.io" || host.ends_with(".icr.io")
}

fn workload(key: &str) -> String {
    format!("codeengine/{key}")
}

/// The one container of an app or job.
fn spec(sb: &SandboxId, v: &Value) -> Result<WorkloadSpec, CloudError> {
    if set(&v["run_volume_mounts"]) {
        return Err(bad("MCLE does not run containers with volume mounts"));
    }
    let image = v["image_reference"]
        .as_str()
        .filter(|i| !i.is_empty())
        .ok_or_else(|| bad("image_reference is required"))?;
    let mut env = BTreeMap::new();
    for list in [&v["computed_env_variables"], &v["run_env_variables"]] {
        for kv in list.as_array().into_iter().flatten() {
            if kv["type"].as_str().is_some_and(|t| t != "literal") {
                return Err(bad(
                    "MCLE does not inject variables from secrets or config maps",
                ));
            }
            if let Some(k) = kv["name"].as_str() {
                env.insert(
                    k.to_string(),
                    kv["value"].as_str().unwrap_or_default().to_string(),
                );
            }
        }
    }
    let limits = app::limits(
        v["scale_memory_limit"]
            .as_str()
            .and_then(app::bytes)
            .unwrap_or(0),
        v["scale_cpu_limit"]
            .as_str()
            .and_then(app::cpus)
            .unwrap_or(0.0),
    );
    let name = v["name"].as_str().unwrap_or("main");
    let mut container = app::container(
        name,
        mcle_engine_compute::image(sb, image, icr),
        strings(&v["run_commands"]),
        strings(&v["run_arguments"]),
        env,
        limits,
    );
    container.spec.working_dir = v["run_working_directory"]
        .as_str()
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    Ok(WorkloadSpec {
        containers: vec![container],
        ..Default::default()
    })
}

/// An app: at least one instance, as scaling to zero is not modelled.
fn app_spec(sb: &SandboxId, v: &Value) -> Result<WorkloadSpec, CloudError> {
    let mut s = spec(sb, v)?;
    let port = v["image_port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .unwrap_or(8080);
    s.ingress_port = Some(port);
    if let Some(c) = s.containers.first_mut() {
        c.spec.env.insert("PORT".into(), port.to_string());
    }
    s.replicas = v["scale_min_instances"]
        .as_u64()
        .unwrap_or(0)
        .max(1)
        .try_into()
        .unwrap_or(u32::MAX);
    s.restart = Restart::Always;
    s.revision = app::label(&format!(
        "{}{}{}{}{}{}",
        v["image_reference"],
        v["run_env_variables"],
        v["run_commands"],
        v["run_arguments"],
        v["scale_cpu_limit"],
        v["scale_memory_limit"],
    ));
    mcle_engine_compute::check(&s)?;
    Ok(s)
}

/// The indices an array specification such as `0-2,5` names.
fn indices(array: &str) -> Result<Vec<u32>, CloudError> {
    let wrong = || {
        bad(format!(
            "`scale_array_spec` must list at most {MAX_JOB_TASKS} indices"
        ))
    };
    let mut out = Vec::new();
    for part in array.split(',') {
        let (from, to) = part.split_once('-').unwrap_or((part, part));
        let from: u32 = from.trim().parse().map_err(|_| wrong())?;
        let to: u32 = to.trim().parse().map_err(|_| wrong())?;
        let count = to.checked_sub(from).ok_or_else(wrong)?;
        if count >= MAX_JOB_TASKS || out.len() + count as usize >= MAX_JOB_TASKS as usize {
            return Err(wrong());
        }
        out.extend(from..=to);
    }
    Ok(out)
}

fn run_spec(sb: &SandboxId, run: &Value) -> Result<WorkloadSpec, CloudError> {
    let mut s = spec(sb, run)?;
    let count = indices(run["scale_array_spec"].as_str().unwrap_or("0"))?.len();
    s.replicas = u32::try_from(count).unwrap_or(u32::MAX);
    s.restart = Restart::OnFailure(
        run["scale_retry_limit"]
            .as_u64()
            .unwrap_or(3)
            .min(10)
            .try_into()
            .unwrap_or(3),
    );
    mcle_engine_compute::check(&s)?;
    Ok(s)
}

/// The hostname in an app's `endpoint`.
fn host_of(v: &Value) -> Option<&str> {
    v["endpoint"].as_str()?.strip_prefix("https://")
}

impl CodeEngine {
    /// Refuses an app MCLE could not run, before it is stored.
    pub(crate) fn check_app(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        if Compute::of(&self.host).available() {
            let store: Store<Value> = Store::new(self.host.state.clone(), records::NS);
            let mut body = body.clone();
            stores::inject(&store, &ctx.sandbox, &mut body)?;
            app_spec(&ctx.sandbox, &body)?;
        }
        Ok(())
    }

    pub(crate) async fn apply_app(&self, sb: &SandboxId, key: &str) -> Result<(), CloudError> {
        let compute = Compute::of(&self.host);
        let store: Store<Value> = Store::new(self.host.state.clone(), records::NS);
        let Some(mut v) = store.get(sb, &format!("{}/{key}", APP.key)) else {
            return Ok(());
        };
        if !compute.available() {
            return Ok(());
        }
        stores::inject(&store, sb, &mut v)?;
        let spec = app_spec(sb, &v)?;
        let port = spec.ingress_port.unwrap_or(8080);
        compute.apply(sb, &workload(key), spec).await?;
        if let Some(host) = host_of(&v) {
            compute.publish(sb, host, &workload(key), port);
        }
        Ok(())
    }

    /// Stops what an app or job run of `key` had running.
    pub(crate) async fn remove_app(&self, sb: &SandboxId, key: &str, record: &Value) {
        let compute = Compute::of(&self.host);
        if let Some(host) = host_of(record) {
            compute.unpublish(sb, host);
        }
        compute.delete(sb, &workload(key)).await;
    }

    pub(crate) async fn remove_runs(&self, r: &Req<'_>, project: &str, job: Option<&str>) {
        for run in self
            .records
            .children(r.ctx, &JOB_RUN, "project_id", project)
        {
            if job.is_some_and(|j| run["job_name"] != j) {
                continue;
            }
            let key = format!("{project}/{}", run["name"].as_str().unwrap_or_default());
            Compute::of(&self.host)
                .delete(&r.ctx.sandbox, &workload(&format!("run/{key}")))
                .await;
            let _ = self.records.delete(r.ctx, &JOB_RUN, &key);
        }
    }

    /// A run as it stands. A finished one is kept as it ended.
    fn run_now(&self, r: &Req, key: &str) -> Result<Value, CloudError> {
        let mut run = self.records.get(r.ctx, &JOB_RUN, key)?;
        if matches!(run["status"].as_str(), Some("completed" | "failed")) {
            return Ok(run);
        }
        let status =
            Compute::of(&self.host).status(&r.ctx.sandbox, &workload(&format!("run/{key}")));
        let Some(s) = status else {
            return Ok(run);
        };
        run["status"] = json!(match (s.finished(), s.failed) {
            (true, 0) => "completed",
            (true, _) => "failed",
            _ if s.running > 0 => "running",
            _ => "pending",
        });
        run["status_details"] = json!({
            "requested": s.desired, "running": s.running, "pending": s.pending,
            "succeeded": s.succeeded, "failed": s.failed, "unknown": 0,
        });
        if s.finished() {
            run["status_details"]["completion_time"] = json!(self.records.now());
            self.records.put(r.ctx, &JOB_RUN, key, &run)?;
        }
        Ok(run)
    }

    async fn create_run(&self, r: &Req<'_>, project: &str) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let job_name = body["job_name"].as_str().unwrap_or_default();
        let mut run = match job_name {
            "" => json!({}),
            _ => self
                .records
                .get(r.ctx, &JOB, &format!("{project}/{job_name}"))?,
        };
        records::merge(&mut run, body);
        if !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        let name = body["name"].as_str().map_or_else(
            || {
                let short = self.records.uuid().replace('-', "");
                let stem: String = job_name.chars().take(48).collect();
                format!("{stem}-run-{}", &short[..5])
            },
            str::to_string,
        );
        if !crate::valid_name(&name, 63) {
            return Err(bad(
                "name must be 1-63 lowercase letters, digits or hyphens, starting with a letter",
            ));
        }
        let key = format!("{project}/{name}");
        if self.records.find(r.ctx, &JOB_RUN, &key).is_some() {
            return Err(conflict(format!("Job run {name} already exists"))
                .with_code("resource_already_exists"));
        }
        run["name"] = json!(name);
        run["job_name"] = json!(job_name);
        run["id"] = json!(self.records.uuid());
        run["project_id"] = json!(project);
        run["resource_type"] = json!("job_run_v2");
        run["created_at"] = json!(self.records.now());
        run["href"] = json!(format!("{}/projects/{project}/job_runs/{name}", r.base()));
        run["status"] = json!("pending");
        let store: Store<Value> = Store::new(self.host.state.clone(), records::NS);
        let mut resolved = run.clone();
        stores::inject(&store, &r.ctx.sandbox, &mut resolved)?;
        let spec = run_spec(&r.ctx.sandbox, &resolved)?;
        Compute::of(&self.host)
            .run_job(&r.ctx.sandbox, &workload(&format!("run/{key}")), spec)
            .await?;
        self.records.create(r.ctx, &JOB_RUN, &key, run)?;
        let mut out = OpOutput::json(strip(&self.run_now(r, &key)?));
        out.status = 202;
        Ok(out)
    }

    pub(crate) async fn job_runs(
        &self,
        r: &Req<'_>,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let project = self.project(r, input.param("project_id").unwrap_or_default())?;
        let pid = project["id"].as_str().unwrap_or_default();
        let key = format!("{pid}/{}", input.param("name").unwrap_or_default());
        match op {
            "create_job_run" => self.create_run(r, pid).await,
            "list_job_runs" => {
                let job = input.query("job_name");
                let runs: Vec<Value> = self
                    .records
                    .children(r.ctx, &JOB_RUN, "project_id", pid)
                    .iter()
                    .filter(|run| job.is_none_or(|j| run["job_name"] == j))
                    .filter_map(|run| {
                        let key = format!("{pid}/{}", run["name"].as_str()?);
                        self.run_now(r, &key).ok().map(|v| strip(&v))
                    })
                    .collect();
                Ok(OpOutput::json(json!({"job_runs": runs, "limit": 50})))
            }
            "get_job_run" => Ok(OpOutput::json(strip(&self.run_now(r, &key)?))),
            _ => {
                self.records.get(r.ctx, &JOB_RUN, &key)?;
                Compute::of(&self.host)
                    .delete(&r.ctx.sandbox, &workload(&format!("run/{key}")))
                    .await;
                self.records.delete(r.ctx, &JOB_RUN, &key)?;
                Ok(OpOutput::empty(202))
            }
        }
    }

    /// A request to an app's endpoint; `None` when no app answers on `host`.
    pub(crate) async fn serve_app(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        host: &str,
    ) -> Option<OpOutput> {
        let compute = Compute::of(&self.host);
        let (key, port) = compute.published(&ctx.sandbox, host)?;
        let path = input.path.split('?').next().unwrap_or_default();
        Some(
            compute
                .serve(&ctx.sandbox, &key, Some(port), input, path)
                .await,
        )
    }

    pub(crate) async fn resume(self: Arc<Self>, sandboxes: Vec<SandboxId>) {
        let store: Store<Value> = Store::new(self.host.state.clone(), records::NS);
        let prefix = format!("{}/", APP.key);
        for sb in sandboxes {
            for (key, v) in store.list(&sb, &prefix) {
                let key = key.strip_prefix(&prefix).unwrap_or(&key);
                self.remove_app(&sb, key, &v).await;
                if let Err(e) = self.apply_app(&sb, key).await {
                    tracing::warn!(app = %key, "Code Engine app not resumed: {e}");
                }
            }
        }
    }
}
