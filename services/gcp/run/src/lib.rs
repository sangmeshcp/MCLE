#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod workloads;

use mcle_cloud_gcp::iam;
use mcle_engine_compute::{app, Compute, ComputeEngine, Phase, WorkloadStatus};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::invoke::{CallTarget, InternalCall};
use mcle_sdk::{
    CloudAdapter, CloudError, CloudId, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    ResourceId, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::SystemTime;

const SERVICE: &str = "service";
const JOB: &str = "job";
const EXECUTIONS: &str = "run-executions";

pub struct Run {
    generic: GenericCrudFacade,
    host: Host,
}

struct Facade(Arc<Run>);

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Facade(Arc::new(Run {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })))
}

fn not_found(name: &str) -> CloudError {
    CloudError::new(
        ErrorKind::NotFound,
        format!("Resource '{name}' was not found"),
    )
    .with_code("NOT_FOUND")
}

fn workload(name: &str) -> String {
    format!("run/{name}")
}

/// `projects/{p}/locations/{l}/{collection}/{id}` as `(p, l, id)`.
fn parts(name: &str) -> (&str, &str, &str) {
    let mut it = name.split('/');
    let project = it.nth(1).unwrap_or_default();
    let location = it.nth(1).unwrap_or_default();
    (project, location, it.nth(1).unwrap_or_default())
}

fn hostname(name: &str) -> String {
    let (project, location, id) = parts(name);
    format!("{id}-{}.{location}.run.app", app::label(project))
}

fn rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn operation(run: &Run, name: &str, kind: &str, mut resource: Value) -> OpOutput {
    let (project, location, _) = parts(name);
    resource["@type"] = json!(format!("type.googleapis.com/google.cloud.run.v2.{kind}"));
    OpOutput::json(json!({
        "name": format!("projects/{project}/locations/{location}/operations/{}", run.host.ids.uuid()),
        "done": true,
        "metadata": resource,
        "response": resource,
    }))
}

/// The counts and condition of an execution, from what the engine reports.
fn outcome(body: &mut Value, status: &WorkloadStatus) {
    body["runningCount"] = json!(status.running);
    body["succeededCount"] = json!(status.succeeded);
    body["failedCount"] = json!(status.failed);
    body["cancelledCount"] = json!(status.instances.iter().filter(|i| i.cancelled).count());
    if let Some(started) = status.instances.iter().filter_map(|i| i.started).min() {
        body["startTime"] = json!(rfc3339(started));
    }
    let state = if !status.finished() {
        "CONDITION_RECONCILING"
    } else if status.failed == 0 {
        "CONDITION_SUCCEEDED"
    } else {
        "CONDITION_FAILED"
    };
    let mut condition = json!({"type": "Completed", "state": state});
    if let Some(why) = &status.failure {
        condition["message"] = json!(why);
    }
    body["conditions"] = json!([condition]);
    if status.finished() {
        let done = status
            .instances
            .iter()
            .filter(|i| i.phase == Phase::Stopped)
            .filter_map(|i| i.stopped)
            .max();
        body["completionTime"] = json!(rfc3339(done.unwrap_or_else(SystemTime::now)));
    }
}

impl Run {
    fn record(&self, sb: &SandboxId, ty: &str, name: &str) -> Result<Value, CloudError> {
        self.generic
            .engine()
            .get(sb, ty, name)
            .map(|r| r.body)
            .ok_or_else(|| not_found(name))
    }

    /// Acting as a service account needs `iam.serviceAccounts.actAs` on it.
    async fn act_as(&self, ctx: &RequestContext, account: &Value) -> Result<(), CloudError> {
        let Some(account) = account.as_str().filter(|a| !a.is_empty()) else {
            return Ok(());
        };
        if !account.contains('@') || account.contains('/') {
            return Err(
                CloudError::invalid("serviceAccount must be a service account's email")
                    .with_code("INVALID_ARGUMENT"),
            );
        }
        self.host
            .invoker()?
            .call(InternalCall {
                cloud: CloudId::GCP,
                target: CallTarget::Op {
                    service: "iam".into(),
                    op: "projects.serviceAccounts.actAs".into(),
                    path_params: vec![
                        ("projectsId".into(), "-".into()),
                        ("serviceAccountsId".into(), account.into()),
                    ],
                },
                sandbox: ctx.sandbox.clone(),
                principal: ctx.principal.clone(),
                scope: ctx.scope.clone(),
                query: Vec::new(),
                headers: Vec::new(),
                body: Value::Null,
                raw: Default::default(),
                origin: ResourceId::GcpName {
                    service: Some("run".into()),
                    path: "services".into(),
                },
                depth: 1,
            })
            .await
            .map(drop)
    }

    /// Runs what a stored service asks for and publishes its hostname.
    async fn apply(&self, sb: &SandboxId, name: &str, body: &Value) -> Result<(), CloudError> {
        let (project, _, id) = parts(name);
        let spec = workloads::service(sb, project, id, body)?;
        let port = spec.ingress_port.unwrap_or(8080);
        let compute = Compute::of(&self.host);
        compute.apply(sb, &workload(name), spec).await?;
        let host = hostname(name);
        compute.publish(sb, &host, &workload(name), port);
        iam::set_names(
            &self.host,
            sb,
            &format!("hosts/{host}"),
            &[name.to_string()],
        )
    }

    async fn remove(&self, sb: &SandboxId, ty: &str, name: &str) {
        let compute = Compute::of(&self.host);
        if ty == SERVICE {
            compute.unpublish(sb, &hostname(name));
            iam::remove_names(&self.host, sb, &format!("hosts/{}", hostname(name)));
            compute.delete(sb, &workload(name)).await;
        } else {
            let prefix = format!("{name}/executions/");
            for (execution, _) in self.host.state.list(EXECUTIONS, sb, &prefix) {
                compute.delete(sb, &workload(&execution)).await;
                self.host.state.delete(EXECUTIONS, sb, &execution);
            }
        }
    }

    /// Creates, changes and deletes of services and jobs: the record is the generic one, and
    /// with a container engine the workload follows it.
    async fn change(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        mut input: OpInput,
        ty: &'static str,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let compute = Compute::of(&self.host);
        let creating = meta.name.ends_with(".create");
        let id_param = if ty == SERVICE {
            "servicesId"
        } else {
            "jobsId"
        };
        let name = {
            let id = input
                .param(id_param)
                .or_else(|| input.query(if ty == SERVICE { "serviceId" } else { "jobId" }))
                .unwrap_or_default();
            format!(
                "projects/{}/locations/{}/{ty}s/{id}",
                input.param("projectsId").unwrap_or_default(),
                input.param("locationsId").unwrap_or_default()
            )
        };
        if meta.name.ends_with(".delete") {
            let out = self.generic.serve(ctx, meta, input).await?;
            self.remove(sb, ty, &name).await;
            return Ok(out);
        }
        if compute.available() {
            // Refused before anything is stored.
            let mut body = if creating {
                Value::Object(Map::new())
            } else {
                self.record(sb, ty, &name)?
            };
            if let (Some(into), Some(from)) = (body.as_object_mut(), input.body.as_object()) {
                into.extend(from.clone());
            }
            let (project, _, id) = parts(&name);
            let account = if ty == SERVICE {
                workloads::service(sb, project, id, &body)?;
                &body["template"]["serviceAccount"]
            } else {
                workloads::job(sb, project, id, &body)?;
                &body["template"]["template"]["serviceAccount"]
            };
            self.act_as(ctx, account).await?;
            if ty == SERVICE && creating && input.body.is_object() {
                let url = format!("https://{}", hostname(&name));
                input.body["uri"] = json!(url);
                input.body["urls"] = json!([url]);
            }
        }
        let out = self.generic.serve(ctx, meta, input).await?;
        if ty == SERVICE && compute.available() {
            let body = self.record(sb, ty, &name)?;
            self.apply(sb, &name, &body).await?;
        }
        Ok(out)
    }

    async fn run_job(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let name = format!(
            "projects/{}/locations/{}/jobs/{}",
            input.param("projectsId").unwrap_or_default(),
            input.param("locationsId").unwrap_or_default(),
            input.param("jobsId").unwrap_or_default()
        );
        let mut job = self.record(sb, JOB, &name)?;
        let compute = Compute::of(&self.host);
        if !compute.available() {
            return Err(Compute::unavailable());
        }
        let overrides = &input.body["overrides"];
        if let Some(count) = overrides["taskCount"].as_u64() {
            job["template"]["taskCount"] = json!(count);
        }
        for change in overrides["containerOverrides"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let containers = job["template"]["template"]["containers"].as_array_mut();
            let target = containers
                .into_iter()
                .flatten()
                .find(|c| change["name"].is_null() || c["name"] == change["name"]);
            let Some(target) = target else {
                return Err(
                    CloudError::invalid("overrides name no container of the job")
                        .with_code("INVALID_ARGUMENT"),
                );
            };
            if change["args"].is_array() {
                target["args"] = change["args"].clone();
            }
            if let Some(env) = change["env"].as_array() {
                let mut all = target["env"].as_array().cloned().unwrap_or_default();
                all.retain(|old| !env.iter().any(|new| new["name"] == old["name"]));
                all.extend(env.clone());
                target["env"] = json!(all);
            }
        }
        let (project, _, id) = parts(&name);
        self.act_as(ctx, &job["template"]["template"]["serviceAccount"])
            .await?;
        let spec = workloads::job(sb, project, id, &job)?;
        let short = self.host.ids.uuid().simple().to_string();
        let execution = format!("{name}/executions/{id}-{}", &short[..5]);
        let now = rfc3339(self.host.clock.now().into());
        let body = json!({
            "name": execution, "job": name, "createTime": now,
            "taskCount": spec.replicas,
            "parallelism": if spec.parallelism == 0 { spec.replicas } else { spec.parallelism },
            "template": job["template"]["template"],
        });
        compute.run_job(sb, &workload(&execution), spec).await?;
        self.host
            .state
            .put(EXECUTIONS, sb, &execution, body.clone());
        let body = self.execution(sb, &execution)?;
        Ok(operation(self, &name, "Execution", body))
    }

    /// An execution as it stands. A finished one is kept as it ended.
    fn execution(&self, sb: &SandboxId, name: &str) -> Result<Value, CloudError> {
        let mut body = self
            .host
            .state
            .get(EXECUTIONS, sb, name)
            .ok_or_else(|| not_found(name))?;
        if body["completionTime"].is_null() {
            if let Some(status) = Compute::of(&self.host).status(sb, &workload(name)) {
                outcome(&mut body, &status);
                if status.finished() {
                    self.host.state.put(EXECUTIONS, sb, name, body.clone());
                }
            }
        }
        Ok(body)
    }

    async fn executions(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let job = format!(
            "projects/{}/locations/{}/jobs/{}",
            input.param("projectsId").unwrap_or_default(),
            input.param("locationsId").unwrap_or_default(),
            input.param("jobsId").unwrap_or_default()
        );
        self.record(sb, JOB, &job)?;
        if op.ends_with(".list") {
            let all: Vec<Value> = self
                .host
                .state
                .list(EXECUTIONS, sb, &format!("{job}/executions/"))
                .into_iter()
                .filter_map(|(name, _)| self.execution(sb, &name).ok())
                .collect();
            return Ok(OpOutput::json(json!({"executions": all})));
        }
        let name = format!(
            "{job}/executions/{}",
            input.param("executionsId").unwrap_or_default()
        );
        let mut body = self.execution(sb, &name)?;
        if op.ends_with(".get") {
            return Ok(OpOutput::json(body));
        }
        let compute = Compute::of(&self.host);
        if op.ends_with(".cancel") {
            if !body["completionTime"].is_null() {
                return Err(CloudError::invalid("The execution has already finished")
                    .with_code("FAILED_PRECONDITION"));
            }
            compute.stop(sb, &workload(&name));
            body["cancelledCount"] = body["taskCount"].clone();
            body["runningCount"] = json!(0);
            body["completionTime"] = json!(rfc3339(self.host.clock.now().into()));
            body["conditions"] =
                json!([{"type": "Completed", "state": "CONDITION_FAILED", "reason": "CANCELLED"}]);
            self.host.state.put(EXECUTIONS, sb, &name, body.clone());
        } else {
            compute.delete(sb, &workload(&name)).await;
            self.host.state.delete(EXECUTIONS, sb, &name);
        }
        Ok(operation(self, &job, "Execution", body))
    }

    /// A request to a service's own URL.
    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let host = input.header("host").unwrap_or_default();
        let host = host.split(':').next().unwrap_or_default();
        let compute = Compute::of(&self.host);
        match compute.published(&ctx.sandbox, host) {
            Some((key, port)) => {
                let path = input.path.split('?').next().unwrap_or_default();
                compute
                    .serve(&ctx.sandbox, &key, Some(port), input, path)
                    .await
            }
            None => OpOutput::json_status(
                404,
                json!({"error": {"code": 404, "message": "Page not found", "status": "NOT_FOUND"}}),
            ),
        }
    }

    async fn resume(self: Arc<Self>, sandboxes: Vec<SandboxId>) {
        for sb in sandboxes {
            for rec in self.generic.engine().list(&sb, SERVICE, "") {
                Compute::of(&self.host)
                    .delete(&sb, &workload(&rec.id))
                    .await;
                if let Err(e) = self.apply(&sb, &rec.id, &rec.body).await {
                    tracing::warn!(service = %rec.id, "Cloud Run service not resumed: {e}");
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Facade {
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
        let run = self.0.clone();
        if !Compute::of(&run.host).available() {
            return;
        }
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(run.resume(sandboxes.to_vec()));
        }
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let run = &self.0;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.starts_with("invoke.") {
            mcle_cloud_gcp::strip_route_marker(&mut input);
            return Ok(run.invoke(ctx, &input).await);
        }
        mcle_cloud_gcp::refuse_dry_run(&input)?;
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = run
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(not_found(&name));
            }
            if let Some(out) = iam::serve_policy_op(&run.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        match meta.name {
            "projects.locations.services.create"
            | "projects.locations.services.patch"
            | "projects.locations.services.delete" => run.change(ctx, meta, input, SERVICE).await,
            "projects.locations.jobs.create"
            | "projects.locations.jobs.patch"
            | "projects.locations.jobs.delete" => run.change(ctx, meta, input, JOB).await,
            "projects.locations.jobs.run" => run.run_job(ctx, &input).await,
            n if n.starts_with("projects.locations.jobs.executions.") => {
                run.executions(ctx, n, &input).await
            }
            _ => run.generic.serve(ctx, meta, input).await,
        }
    }
}
