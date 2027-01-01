//! Running tasks: `RunTask` and services, over the compute engine.
//!
//! The records here are the desired state. They are exported with the rest of the state, and
//! what they ask to run is started again after an import.

use crate::spec::{self, LogConfig};
use crate::{client_error, Ecs};
use mcle_cloud_aws::sessions;
use mcle_cloud_aws::targets::role_principal;
use mcle_engine_compute::{
    Compute, ComputeEngine, InstanceStatus, Observer, Phase, Restart, Served, WorkloadSpec,
    WorkloadStatus,
};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::invoke::{CallTarget, InternalCall, Invoker};
use mcle_sdk::{
    Body, CloudError, CloudId, OpInput, OpOutput, Principal, RequestContext, ResourceId, SandboxId,
    Scope, StateStore,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const TASKS: &str = "ecs-tasks";
pub(crate) const SERVICES: &str = "ecs-services";
/// How long task role credentials last; a task that runs longer outlives them.
const CREDENTIALS_SECONDS: i64 = 7 * 24 * 3600;
const MAX_RUN_COUNT: u64 = 10;

/// Where a request or a record acts.
#[derive(Clone)]
pub(crate) struct Place {
    pub(crate) sb: SandboxId,
    pub(crate) account: String,
    pub(crate) region: String,
}

impl Place {
    pub(crate) fn of(ctx: &RequestContext) -> Place {
        let (account, region) = crate::scope(ctx);
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    fn from_record(sb: &SandboxId, r: &Value) -> Place {
        Place {
            sb: sb.clone(),
            account: text(&r["account"]),
            region: text(&r["region"]),
        }
    }

    pub(crate) fn arn(&self, rest: &str) -> String {
        format!("arn:aws:ecs:{}:{}:{rest}", self.region, self.account)
    }

    pub(crate) fn key(&self, cluster: &str, name: &str) -> String {
        format!("{}/{}/{cluster}/{name}", self.account, self.region)
    }

    pub(crate) fn task_workload(&self, cluster: &str, id: &str) -> String {
        format!("ecs/{}/{}/{cluster}/task/{id}", self.account, self.region)
    }

    pub(crate) fn service_workload(&self, cluster: &str, name: &str) -> String {
        format!(
            "ecs/{}/{}/{cluster}/service/{name}",
            self.account, self.region
        )
    }
}

pub(crate) fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

/// The last part of a name or ARN.
pub(crate) fn short(v: &str) -> &str {
    v.rsplit('/').next().unwrap_or(v)
}

fn seconds(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message.into()).with_code(code)
}

/// What became of one task, as kept once it has stopped.
fn outcome(i: &InstanceStatus) -> Value {
    let phase = match i.phase {
        Phase::Pending => "PENDING",
        Phase::Running => "RUNNING",
        Phase::Stopped => "STOPPED",
    };
    let codes: Map<String, Value> = i
        .exit_codes
        .iter()
        .map(|(n, c)| (n.clone(), json!(c)))
        .collect();
    json!({
        "status": phase,
        "ip": i.ip.map(|ip| ip.to_string()),
        "created": seconds(i.created),
        "started": i.started.map(seconds),
        "stopped": i.stopped.map(seconds),
        "exitCodes": codes,
        "reason": i.reason,
        "cancelled": i.cancelled,
    })
}

/// Sends what tasks write to CloudWatch Logs, and keeps how a `RunTask` task ended.
struct Watch {
    invoker: Option<Weak<dyn Invoker>>,
    state: Arc<dyn StateStore>,
    clock: Arc<dyn mcle_sdk::Clock>,
    place: Place,
    /// The record of a `RunTask` task.
    record: Option<String>,
    logs: HashMap<String, LogConfig>,
    principal: Option<Principal>,
    streams: Mutex<HashSet<String>>,
}

async fn call(
    invoker: &Arc<dyn Invoker>,
    place: &Place,
    principal: &Principal,
    service: &str,
    op: &str,
    body: Value,
) -> Result<Value, CloudError> {
    let out = invoker
        .call(InternalCall {
            cloud: CloudId::AWS,
            target: CallTarget::Op {
                service: service.into(),
                op: op.into(),
                path_params: Vec::new(),
            },
            sandbox: place.sb.clone(),
            principal: principal.clone(),
            scope: Scope::Aws {
                account: place.account.clone(),
                region: place.region.clone(),
            },
            query: Vec::new(),
            headers: Vec::new(),
            body,
            raw: Default::default(),
            origin: ResourceId::Arn {
                partition: "aws".into(),
                service: "ecs".into(),
                region: place.region.clone(),
                account: place.account.clone(),
                resource: "cluster".into(),
            },
            depth: 1,
        })
        .await?;
    Ok(match out.body {
        Body::Json(v) => v,
        Body::Bytes { data, .. } => serde_json::from_slice(&data).unwrap_or_default(),
        _ => Value::Null,
    })
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, instance: &str, container: &str, lines: Vec<String>) {
        let (Some(config), Some(principal)) = (self.logs.get(container), &self.principal) else {
            return;
        };
        let Some(invoker) = self.invoker.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        let mut place = self.place.clone();
        if let Some(region) = &config.region {
            place.region = region.clone();
        }
        // A task's id is the last part of its ARN.
        let task = self.record.as_deref().map_or(instance, short);
        let stream = match &config.prefix {
            Some(p) => format!("{p}/{container}/{task}"),
            None => format!("{task}/{container}"),
        };
        let new = self
            .streams
            .lock()
            .map(|mut s| s.insert(stream.clone()))
            .unwrap_or_default();
        if new {
            if config.create_group {
                // An existing group is not an error.
                let body = json!({"logGroupName": config.group});
                let _ = call(&invoker, &place, principal, "logs", "CreateLogGroup", body).await;
            }
            let body = json!({"logGroupName": config.group, "logStreamName": stream});
            if let Err(e) = call(&invoker, &place, principal, "logs", "CreateLogStream", body).await
            {
                tracing::debug!("awslogs: {e}");
            }
        }
        let now = self.clock.now().unix_timestamp_nanos() / 1_000_000;
        // Within the limits of one PutLogEvents.
        let mut batches: Vec<Vec<Value>> = vec![Vec::new()];
        let mut size = 0;
        for line in lines {
            let message = if line.is_empty() { " ".into() } else { line };
            if size + message.len() > 900_000 {
                batches.push(Vec::new());
                size = 0;
            }
            size += message.len() + 26;
            if let Some(b) = batches.last_mut() {
                b.push(json!({"timestamp": now as u64, "message": message}));
            }
        }
        for events in batches.into_iter().filter(|b| !b.is_empty()) {
            let body = json!({"logGroupName": config.group, "logStreamName": stream,
                "logEvents": events});
            if let Err(e) = call(&invoker, &place, principal, "logs", "PutLogEvents", body).await {
                tracing::warn!(group = %config.group, "awslogs: {e}");
            }
        }
    }

    async fn stopped(&self, status: &InstanceStatus) {
        let Some(key) = &self.record else { return };
        let _turn = crate::turn();
        if let Some(mut r) = self.state.get(TASKS, &self.place.sb, key) {
            r["final"] = outcome(status);
            r["desired"] = json!("STOPPED");
            self.state.put(TASKS, &self.place.sb, key, r);
        }
    }
}

impl Ecs {
    /// The role a task definition and its overrides name, by `taskRoleArn` or
    /// `executionRoleArn`.
    fn role<'a>(def: &'a Value, overrides: &'a Value, field: &str) -> Option<&'a str> {
        overrides[field]
            .as_str()
            .or_else(|| def[field].as_str())
            .filter(|r| !r.is_empty())
    }

    /// A role that exists must trust ECS tasks.
    fn check_trust(&self, sb: &SandboxId, role: &str) -> Result<(), CloudError> {
        let parts: Vec<&str> = role.split(':').collect();
        if parts.len() != 6 || parts[2] != "iam" || !parts[5].starts_with("role/") {
            return Ok(());
        }
        let name = short(role);
        let Some(record) =
            CrudEngine::new(&self.host).get(sb, "role", &format!("{}/{name}", parts[4]))
        else {
            return Ok(());
        };
        let policy = &record.body["AssumeRolePolicyDocument"];
        let document = policy
            .as_str()
            .map_or_else(|| policy.to_string(), str::to_string);
        if policy.is_null() || document.contains("ecs-tasks.") {
            return Ok(());
        }
        Err(client_error(format!(
            "ECS was unable to assume the role '{role}'. Please verify that the ECS task role \
             has a trust relationship with ecs-tasks.amazonaws.com."
        )))
    }

    /// `iam:PassRole` for the roles the stored definition holds: a caller who may run a task
    /// gets to act as them.
    pub(crate) async fn check_pass(
        &self,
        ctx: &RequestContext,
        def: &Value,
    ) -> Result<(), CloudError> {
        let invoker = self.host.invoker()?;
        let place = Place::of(ctx);
        for field in ["taskRoleArn", "executionRoleArn"] {
            if let Some(role) = def[field].as_str().filter(|r| !r.is_empty()) {
                let body = json!({"RoleArn": role});
                call(
                    &invoker,
                    &place,
                    &ctx.principal,
                    "ecs",
                    "McleCheckPassRole",
                    body,
                )
                .await?;
            }
        }
        Ok(())
    }

    /// The values of the `secrets` of a definition, read as the execution role.
    async fn secrets(
        &self,
        place: &Place,
        principal: Option<&Principal>,
        secrets: &[(String, String)],
    ) -> Result<Vec<(String, String)>, CloudError> {
        let mut out = Vec::new();
        if secrets.is_empty() {
            return Ok(out);
        }
        let principal = principal.ok_or_else(|| {
            client_error("Secrets need an executionRoleArn in the task definition.")
        })?;
        let invoker = self.host.invoker()?;
        for (name, from) in secrets {
            let parts: Vec<&str> = from.split(':').collect();
            let value = if parts.get(2) == Some(&"secretsmanager") {
                // `secret-arn:json-key:version-stage:version-id`, the last three optional.
                let id = parts.iter().take(7).copied().collect::<Vec<_>>().join(":");
                let mut body = json!({"SecretId": id});
                for (at, field) in [(8, "VersionStage"), (9, "VersionId")] {
                    if let Some(v) = parts.get(at).filter(|v| !v.is_empty()) {
                        body[field] = json!(v);
                    }
                }
                let got = call(
                    &invoker,
                    place,
                    principal,
                    "secretsmanager",
                    "GetSecretValue",
                    body,
                )
                .await?;
                let secret = text(&got["SecretString"]);
                match parts.get(7).filter(|k| !k.is_empty()) {
                    None => secret,
                    Some(key) => serde_json::from_str::<Value>(&secret)
                        .ok()
                        .and_then(|v| v.get(*key).cloned())
                        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                        .ok_or_else(|| client_error(format!("The secret has no key `{key}`")))?,
                }
            } else {
                let body = json!({"Name": from, "WithDecryption": true});
                let got = call(&invoker, place, principal, "ssm", "GetParameter", body).await?;
                text(&got["Parameter"]["Value"])
            };
            out.push((name.clone(), value));
        }
        Ok(out)
    }

    /// The workload of one task definition with its overrides.
    async fn workload(
        &self,
        place: &Place,
        cluster: &str,
        def: &Value,
        overrides: &Value,
        record: Option<String>,
    ) -> Result<WorkloadSpec, CloudError> {
        let containers = spec::containers(&place.sb, def, overrides)?;
        let cluster_arn = place.arn(&format!("cluster/{cluster}"));
        let session = self.host.ids.uuid().simple().to_string();
        let execution = Self::role(def, overrides, "executionRoleArn");
        let task_role = Self::role(def, overrides, "taskRoleArn");
        for role in [execution, task_role].into_iter().flatten() {
            self.check_trust(&place.sb, role)?;
        }
        let principal = execution.map(|r| role_principal(r, "ecs-tasks", &session, &cluster_arn));
        let mut env: Vec<(String, String)> = vec![
            ("AWS_REGION".into(), place.region.clone()),
            ("AWS_DEFAULT_REGION".into(), place.region.clone()),
            (
                "AWS_ENDPOINT_URL".into(),
                self.host.config().public_base_url,
            ),
            ("AWS_EXECUTION_ENV".into(), "AWS_ECS_FARGATE".into()),
        ];
        let mut served = Vec::new();
        if let Some(role) = task_role {
            let account = role.split(':').nth(4).filter(|a| !a.is_empty());
            let account = account.unwrap_or(&place.account);
            let name = short(role);
            let mut s = sessions::mint(
                &self.host,
                account,
                &format!("arn:aws:sts::{account}:assumed-role/{name}/{session}"),
                &format!("AROA{}:{session}", session[..16].to_ascii_uppercase()),
                CREDENTIALS_SECONDS,
            );
            s.sandbox = Some(place.sb.0.clone());
            s.role_arn = Some(role.to_string());
            sessions::save(&self.host, &s);
            served.push(Served {
                env: "AWS_CONTAINER_CREDENTIALS_FULL_URI".into(),
                body: json!({"RoleArn": role, "AccessKeyId": s.access_key_id,
                    "SecretAccessKey": s.secret_access_key, "Token": s.session_token,
                    "Expiration": s.expiration})
                .to_string()
                .into(),
            });
            // SDKs refuse a credentials URL that is not on the loopback or ECS's own address,
            // so the same credentials are also given directly.
            env.extend([
                ("AWS_ACCESS_KEY_ID".into(), s.access_key_id),
                ("AWS_SECRET_ACCESS_KEY".into(), s.secret_access_key),
                ("AWS_SESSION_TOKEN".into(), s.session_token),
            ]);
        }
        let mut logs = HashMap::new();
        let mut defs = Vec::new();
        for mut c in containers {
            for (name, value) in &env {
                c.def
                    .spec
                    .env
                    .entry(name.clone())
                    .or_insert_with(|| value.clone());
            }
            let secrets = self.secrets(place, principal.as_ref(), &c.secrets).await?;
            c.def.spec.env.extend(secrets);
            if let Some(config) = c.logs {
                if principal.is_none() {
                    return Err(client_error(
                        "Fargate requires task definition to have execution role ARN to support \
                         log driver awslogs.",
                    ));
                }
                logs.insert(c.def.name.clone(), config);
            }
            defs.push(c.def);
        }
        Ok(WorkloadSpec {
            containers: defs,
            replicas: 1,
            restart: Restart::Never,
            served,
            observer: Some(Arc::new(Watch {
                invoker: self.host.invoker().ok().map(|i| Arc::downgrade(&i)),
                state: self.host.state.clone(),
                clock: self.host.clock.clone(),
                place: place.clone(),
                record,
                logs,
                principal,
                streams: Mutex::default(),
            })),
            ..Default::default()
        })
    }

    /// The name of an existing cluster a request names; `default` when it names none.
    pub(crate) fn cluster(&self, place: &Place, named: &Value) -> Result<String, CloudError> {
        let name = short(
            named
                .as_str()
                .filter(|c| !c.is_empty())
                .unwrap_or("default"),
        );
        let found = CrudEngine::new(&self.host)
            .list(
                &place.sb,
                "cluster",
                &format!("{}/{}", place.account, place.region),
            )
            .iter()
            .any(|c| c.name == name);
        if found {
            Ok(name.to_string())
        } else {
            Err(error("ClusterNotFoundException", "Cluster not found."))
        }
    }

    pub(crate) fn service_records(&self, place: &Place, cluster: &str) -> Vec<Value> {
        self.host
            .state
            .list(SERVICES, &place.sb, &place.key(cluster, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    pub(crate) fn task_records(&self, place: &Place, cluster: &str) -> Vec<(String, Value)> {
        self.host
            .state
            .list(TASKS, &place.sb, &place.key(cluster, ""))
    }

    /// The task definition a record names, which may since have been deregistered.
    pub(crate) fn definition(&self, place: &Place, arn: &str) -> Value {
        let (family, revision) = crate::parse_reference(arn);
        CrudEngine::new(&self.host)
            .list(
                &place.sb,
                crate::TASK_DEFINITION,
                &format!("{}/{}", place.account, place.region),
            )
            .into_iter()
            .find(|r| crate::family_of(r) == family && Some(crate::revision_of(r)) == revision)
            .map(|r| r.body)
            .unwrap_or_default()
    }

    #[allow(clippy::too_many_arguments)]
    fn task_view(
        &self,
        place: &Place,
        cluster: &str,
        id: &str,
        record: &Value,
        status: &Value,
        def: &Value,
    ) -> Value {
        let arn = place.arn(&format!("task/{cluster}/{id}"));
        let last = status["status"].as_str().unwrap_or("PENDING");
        let containers: Vec<Value> = def["containerDefinitions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let name = c["name"].as_str().unwrap_or_default();
                let mut out = json!({
                    "containerArn": format!("{}/{name}", place.arn(&format!("container/{cluster}/{id}"))),
                    "taskArn": arn, "name": name, "image": c["image"],
                    "lastStatus": last, "healthStatus": "UNKNOWN",
                });
                if let Some(code) = status["exitCodes"].get(name) {
                    out["exitCode"] = code.clone();
                    out["lastStatus"] = json!("STOPPED");
                }
                if let Some(ip) = status["ip"].as_str() {
                    out["networkInterfaces"] = json!([{"privateIpv4Address": ip}]);
                }
                out
            })
            .collect();
        let mut out = json!({
            "taskArn": arn,
            "clusterArn": place.arn(&format!("cluster/{cluster}")),
            "taskDefinitionArn": record["definition"],
            "lastStatus": last,
            "desiredStatus": record["desired"].as_str().unwrap_or("RUNNING"),
            "containers": containers,
            "launchType": record["launchType"].as_str().unwrap_or("FARGATE"),
            "group": record["group"],
            "overrides": record.get("overrides").filter(|o| !o.is_null()).cloned()
                .unwrap_or_else(|| json!({"containerOverrides": []})),
            "createdAt": status.get("created").filter(|v| !v.is_null()).unwrap_or(&record["created"]),
            "attachments": [],
            "healthStatus": "UNKNOWN",
            "version": 1,
            "tags": record.get("tags").cloned().unwrap_or_else(|| json!([])),
        });
        for k in ["cpu", "memory"] {
            if !def[k].is_null() {
                out[k] = def[k].clone();
            }
        }
        if !record["containerInstance"].is_null() {
            out["containerInstanceArn"] = record["containerInstance"].clone();
        }
        if !record["startedBy"].is_null() {
            out["startedBy"] = record["startedBy"].clone();
        }
        if let Some(t) = status["started"].as_f64() {
            out["startedAt"] = json!(t);
        }
        if last == "STOPPED" {
            out["desiredStatus"] = json!("STOPPED");
            out["stoppedAt"] = status["stopped"].clone();
            let asked = status["cancelled"] == true;
            let reason = record["stopReason"]
                .as_str()
                .or_else(|| status["reason"].as_str())
                .unwrap_or("Essential container in task exited");
            out["stoppedReason"] = json!(reason);
            out["stopCode"] = json!(if asked {
                "UserInitiated"
            } else if reason.starts_with("Cannot") {
                "TaskFailedToStart"
            } else {
                "EssentialContainerExited"
            });
        }
        out
    }

    /// The view of a `RunTask` task.
    fn standalone(&self, place: &Place, cluster: &str, id: &str, record: &Value) -> Value {
        let status = match &record["final"] {
            Value::Null => Compute::of(&self.host)
                .status(&place.sb, &place.task_workload(cluster, id))
                .and_then(|s| s.instances.last().map(outcome))
                .unwrap_or_default(),
            done => done.clone(),
        };
        let def = self.definition(place, record["definition"].as_str().unwrap_or_default());
        self.task_view(place, cluster, id, record, &status, &def)
    }

    /// Every task of a cluster, as `(id, view, service)`.
    pub(crate) fn tasks(
        &self,
        place: &Place,
        cluster: &str,
    ) -> Vec<(String, Value, Option<String>)> {
        let mut out: Vec<(String, Value, Option<String>)> = self
            .task_records(place, cluster)
            .into_iter()
            .map(|(key, r)| {
                let id = short(&key).to_string();
                let view = self.standalone(place, cluster, &id, &r);
                (id, view, None)
            })
            .collect();
        let compute = Compute::of(&self.host);
        for service in self
            .service_records(place, cluster)
            .into_iter()
            .chain(self.task_set_workloads(place, cluster))
        {
            let name = text(&service["name"]);
            let Some(status) = compute.status(&place.sb, &place.service_workload(cluster, &name))
            else {
                continue;
            };
            let def = self.definition(place, service["definition"].as_str().unwrap_or_default());
            let record = json!({
                "definition": service["definition"], "group": format!("service:{name}"),
                "startedBy": format!("ecs-svc/{}", text(&service["deployment"])),
                "launchType": service["launchType"],
                "desired": "RUNNING",
            });
            for i in &status.instances {
                let view = self.task_view(place, cluster, &i.id, &record, &outcome(i), &def);
                // A task set's tasks are listed under its service.
                let owner = name.split_once('~').map_or(name.as_str(), |(s, _)| s);
                out.push((i.id.clone(), view, Some(owner.to_string())));
            }
        }
        out
    }

    pub(crate) async fn run_task(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let compute = Compute::of(&self.host);
        if !compute.available() {
            return Err(Compute::unavailable());
        }
        let cluster = self.cluster(&place, &b["cluster"])?;
        let count = match &b["count"] {
            Value::Null => 1,
            n => n
                .as_u64()
                .filter(|n| (1..=MAX_RUN_COUNT).contains(n))
                .ok_or_else(|| {
                    error(
                        "InvalidParameterException",
                        "count should be between 1 and 10",
                    )
                })?,
        };
        let def = self
            .resolve(ctx, b["taskDefinition"].as_str().unwrap_or_default())?
            .body;
        if def["status"] != "ACTIVE" {
            return Err(client_error("TaskDefinition is inactive"));
        }
        self.check_pass(ctx, &def).await?;
        let group = b["group"].as_str().map_or_else(
            || format!("family:{}", text(&def["family"])),
            str::to_string,
        );
        let mut tasks = Vec::new();
        for _ in 0..count {
            let started = self.start_one(&place, &cluster, &def, b, &group, &Value::Null);
            tasks.push(started.await?);
        }
        Ok(OpOutput::json(json!({"tasks": tasks, "failures": []})))
    }

    /// Starts one task of `def`, on a container instance where one is named.
    pub(crate) async fn start_one(
        &self,
        place: &Place,
        cluster: &str,
        def: &Value,
        b: &Value,
        group: &str,
        instance: &Value,
    ) -> Result<Value, CloudError> {
        let compute = Compute::of(&self.host);
        let overrides = b["overrides"].clone();
        let id = self.host.ids.uuid().simple().to_string();
        let key = place.key(cluster, &id);
        let spec = self
            .workload(place, cluster, def, &overrides, Some(key.clone()))
            .await?;
        let mut record = json!({
            "account": place.account, "region": place.region, "cluster": cluster,
            "definition": def["taskDefinitionArn"], "overrides": overrides,
            "group": group, "startedBy": b["startedBy"], "launchType": b["launchType"],
            "desired": "RUNNING", "created": self.epoch(), "tags": b["tags"].as_array(),
        });
        if !instance.is_null() {
            record["containerInstance"] = instance.clone();
            record["launchType"] = json!("EC2");
        }
        self.host.state.put(TASKS, &place.sb, &key, record.clone());
        if let Err(e) = compute
            .run_job(&place.sb, &place.task_workload(cluster, &id), spec)
            .await
        {
            self.host.state.delete(TASKS, &place.sb, &key);
            return Err(e);
        }
        Ok(self.standalone(place, cluster, &id, &record))
    }

    pub(crate) fn stop_task(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let id = short(b["task"].as_str().unwrap_or_default()).to_string();
        let reason = b["reason"]
            .as_str()
            .unwrap_or("Task stopped by user")
            .to_string();
        let found = self.tasks(&place, &cluster).into_iter().find(|t| t.0 == id);
        let Some((_, mut view, service)) = found else {
            return Err(error(
                "InvalidParameterException",
                "The referenced task was not found.",
            ));
        };
        let compute = Compute::of(&self.host);
        match service {
            Some(name) => {
                let name = self.holding(&place, &cluster, &name, &id);
                compute.stop_instance(&place.sb, &place.service_workload(&cluster, &name), &id);
            }
            None => {
                let key = place.key(&cluster, &id);
                if let Some(mut r) = self.host.state.get(TASKS, &place.sb, &key) {
                    r["desired"] = json!("STOPPED");
                    r["stopReason"] = json!(reason);
                    self.host.state.put(TASKS, &place.sb, &key, r);
                }
                compute.stop(&place.sb, &place.task_workload(&cluster, &id));
            }
        }
        view["desiredStatus"] = json!("STOPPED");
        view["stoppedReason"] = json!(reason);
        view["stopCode"] = json!("UserInitiated");
        Ok(OpOutput::json(json!({"task": view})))
    }

    pub(crate) fn describe_tasks(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &input.body["cluster"])?;
        let wanted: Vec<&str> = input.body["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(100)
            .collect();
        if wanted.is_empty() {
            return Err(error("InvalidParameterException", "Tasks cannot be empty."));
        }
        let all = self.tasks(&place, &cluster);
        let mut tasks = Vec::new();
        let mut failures = Vec::new();
        for w in wanted {
            match all.iter().find(|t| t.0 == short(w)) {
                Some(t) => tasks.push(t.1.clone()),
                None => failures.push(json!({"arn": w, "reason": "MISSING"})),
            }
        }
        Ok(OpOutput::json(
            json!({"tasks": tasks, "failures": failures}),
        ))
    }

    pub(crate) fn list_tasks(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let desired = b["desiredStatus"].as_str().unwrap_or("RUNNING");
        let arns: Vec<Value> = self
            .tasks(&place, &cluster)
            .into_iter()
            .filter(|(_, t, service)| {
                t["desiredStatus"] == desired
                    && b["containerInstance"].as_str().is_none_or(|c| {
                        t["containerInstanceArn"]
                            .as_str()
                            .is_some_and(|a| short(a) == short(c))
                    })
                    && b["serviceName"]
                        .as_str()
                        .is_none_or(|s| service.as_deref() == Some(short(s)))
                    && b["startedBy"].as_str().is_none_or(|s| t["startedBy"] == s)
                    && b["family"].as_str().is_none_or(|f| {
                        t["taskDefinitionArn"]
                            .as_str()
                            .is_some_and(|a| crate::parse_reference(a).0 == f)
                    })
            })
            .map(|(_, t, _)| t["taskArn"].clone())
            .collect();
        Ok(OpOutput::json(json!({"taskArns": arns})))
    }

    fn service_view(&self, place: &Place, r: &Value) -> Value {
        let cluster = text(&r["cluster"]);
        let name = text(&r["name"]);
        let active = r["status"] == "ACTIVE";
        let status = active
            .then(|| {
                Compute::of(&self.host).status(&place.sb, &place.service_workload(&cluster, &name))
            })
            .flatten()
            .unwrap_or_else(WorkloadStatus::default);
        let desired = r["desired"].as_u64().unwrap_or(0);
        let steady = u64::from(status.running) == desired && status.pending == 0;
        let mut out = json!({
            "serviceArn": place.arn(&format!("service/{cluster}/{name}")),
            "serviceName": name,
            "clusterArn": place.arn(&format!("cluster/{cluster}")),
            "status": r["status"],
            "desiredCount": desired,
            "runningCount": status.running,
            "pendingCount": status.pending,
            "taskDefinition": r["definition"],
            "launchType": r["launchType"].as_str().unwrap_or("FARGATE"),
            "schedulingStrategy": "REPLICA",
            "loadBalancers": r.get("loadBalancers").filter(|v| !v.is_null()).cloned()
                .unwrap_or_else(|| json!([])),
            "serviceRegistries": [],
            "createdAt": r["created"],
            "events": [],
            "deployments": [{
                "id": format!("ecs-svc/{}", text(&r["deployment"])),
                "status": "PRIMARY",
                "taskDefinition": r["definition"],
                "desiredCount": desired,
                "runningCount": status.running,
                "pendingCount": status.pending,
                "failedTasks": status.instances.iter()
                    .filter(|i| i.phase == Phase::Stopped && !i.cancelled).count(),
                "rolloutState": if steady { "COMPLETED" } else { "IN_PROGRESS" },
                "rolloutStateReason": status.failure,
                "createdAt": r["updated"],
                "updatedAt": r["updated"],
            }],
        });
        if r["controller"] == "EXTERNAL" {
            let sets = self.task_sets(place, &cluster, &name);
            let views: Vec<Value> = sets.iter().map(|t| self.task_set_view(place, t)).collect();
            let count = |k: &str| views.iter().filter_map(|v| v[k].as_u64()).sum::<u64>();
            out["runningCount"] = json!(count("runningCount"));
            out["pendingCount"] = json!(count("pendingCount"));
            out["taskSets"] = json!(views);
            out["deploymentController"] = json!({"type": "EXTERNAL"});
            out["deployments"] = json!([]);
            if let Some(o) = out.as_object_mut() {
                o.remove("taskDefinition");
            }
        }
        for k in ["networkConfiguration", "deploymentConfiguration", "tags"] {
            if !r[k].is_null() {
                out[k] = r[k].clone();
            }
        }
        out
    }

    /// Makes the running tasks of a service what its record asks for.
    pub(crate) async fn apply_service(&self, place: &Place, r: &Value) -> Result<(), CloudError> {
        let cluster = text(&r["cluster"]);
        let name = text(&r["name"]);
        let key = place.service_workload(&cluster, &name);
        let compute = Compute::of(&self.host);
        let def = self.definition(place, r["definition"].as_str().unwrap_or_default());
        let desired = r["desired"].as_u64().unwrap_or(0);
        let mut spec = self
            .workload(place, &cluster, &def, &Value::Null, None)
            .await?;
        spec.replicas = u32::try_from(desired).unwrap_or(u32::MAX);
        spec.restart = Restart::Always;
        spec.revision = format!("{}#{}", text(&r["definition"]), text(&r["deployment"]));
        compute.apply(&place.sb, &key, spec).await?;
        for lb in r["loadBalancers"].as_array().into_iter().flatten() {
            let port = lb["containerPort"]
                .as_u64()
                .and_then(|p| u16::try_from(p).ok());
            if let (Some(tg), Some(port)) = (lb["targetGroupArn"].as_str(), port) {
                compute.publish(&place.sb, tg, &key, port);
            }
        }
        Ok(())
    }

    pub(crate) fn check_replicas(n: &Value) -> Result<u64, CloudError> {
        n.as_u64()
            .filter(|n| *n <= u64::from(mcle_engine_compute::MAX_REPLICAS))
            .ok_or_else(|| {
                error(
                    "InvalidParameterException",
                    format!(
                        "desiredCount must be from 0 to {}, the most MCLE runs",
                        mcle_engine_compute::MAX_REPLICAS
                    ),
                )
            })
    }

    pub(crate) async fn create_service(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let name = b["serviceName"]
            .as_str()
            .filter(|n| {
                (1..=255).contains(&n.len())
                    && n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            })
            .ok_or_else(|| {
                error(
                    "InvalidParameterException",
                    "serviceName is missing or invalid",
                )
            })?;
        if b["schedulingStrategy"]
            .as_str()
            .is_some_and(|s| s != "REPLICA")
        {
            return Err(error(
                "InvalidParameterException",
                "MCLE runs REPLICA services only",
            ));
        }
        let key = place.key(&cluster, name);
        if self
            .host
            .state
            .get(SERVICES, &place.sb, &key)
            .is_some_and(|r| r["status"] == "ACTIVE")
        {
            return Err(error(
                "InvalidParameterException",
                "Creation of service was not idempotent.",
            ));
        }
        let desired = Self::check_replicas(&b["desiredCount"])?;
        if desired > 0 && !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        let external = b["deploymentController"]["type"] == "EXTERNAL";
        let def = if external {
            if !b["taskDefinition"].is_null() || !b["loadBalancers"].is_null() {
                return Err(error(
                    "InvalidParameterException",
                    "A service with an EXTERNAL deployment controller takes its task definition and load balancers from its task sets.",
                ));
            }
            Value::Null
        } else {
            let def = self
                .resolve(ctx, b["taskDefinition"].as_str().unwrap_or_default())?
                .body;
            self.check_pass(ctx, &def).await?;
            def
        };
        let mut record = json!({
            "account": place.account, "region": place.region, "cluster": cluster, "name": name,
            "definition": def["taskDefinitionArn"], "desired": desired, "status": "ACTIVE",
            "deployment": self.host.ids.uuid().simple().to_string(),
            "loadBalancers": b["loadBalancers"], "launchType": b["launchType"],
            "networkConfiguration": b["networkConfiguration"],
            "deploymentConfiguration": b["deploymentConfiguration"], "tags": b["tags"],
            "created": self.epoch(), "updated": self.epoch(),
        });
        if external {
            record["controller"] = json!("EXTERNAL");
        } else {
            // What cannot be run is refused before anything is stored.
            spec::containers(&place.sb, &def, &Value::Null)?;
            if Compute::of(&self.host).available() {
                self.apply_service(&place, &record).await?;
            }
        }
        {
            let _turn = crate::turn();
            if self.service(&place, &cluster, &b["serviceName"]).is_ok() {
                return Err(error(
                    "InvalidParameterException",
                    "Creation of service was not idempotent.",
                ));
            }
            self.host
                .state
                .put(SERVICES, &place.sb, &key, record.clone());
        }
        Ok(OpOutput::json(
            json!({"service": self.service_view(&place, &record)}),
        ))
    }

    fn service(
        &self,
        place: &Place,
        cluster: &str,
        named: &Value,
    ) -> Result<(String, Value), CloudError> {
        let name = short(named.as_str().unwrap_or_default());
        let key = place.key(cluster, name);
        self.host
            .state
            .get(SERVICES, &place.sb, &key)
            .filter(|r| r["status"] == "ACTIVE")
            .map(|r| (key, r))
            .ok_or_else(|| error("ServiceNotFoundException", "Service not found."))
    }

    /// Lets `edit` change the record of the active service `arn` names.
    pub(crate) fn edit_service(
        &self,
        ctx: &RequestContext,
        arn: &str,
        edit: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<(), CloudError> {
        let place = Place::of(ctx);
        let mut parts = arn.rsplitn(3, '/');
        let (name, cluster) = (parts.next(), parts.next());
        let found = name.zip(cluster).and_then(|(name, cluster)| {
            let key = place.key(cluster, name);
            let record = self.host.state.get(SERVICES, &place.sb, &key)?;
            let own = arn == place.arn(&format!("service/{cluster}/{name}"));
            (own && record["status"] == "ACTIVE").then_some((key, record))
        });
        let (key, mut record) =
            found.ok_or_else(|| error("ServiceNotFoundException", "Service not found."))?;
        edit(&mut record)?;
        self.host.state.put(SERVICES, &place.sb, &key, record);
        Ok(())
    }

    pub(crate) async fn update_service(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let (key, mut record) = self.service(&place, &cluster, &b["service"])?;
        let read = record.clone();
        if record["controller"] == "EXTERNAL" {
            if !b["taskDefinition"].is_null()
                || !b["loadBalancers"].is_null()
                || b["forceNewDeployment"] == true
            {
                return Err(error(
                    "InvalidParameterException",
                    "Update the task sets of a service with an EXTERNAL deployment controller.",
                ));
            }
            if !b["desiredCount"].is_null() {
                record["desired"] = json!(Self::check_replicas(&b["desiredCount"])?);
                record["updated"] = self.epoch();
                self.host
                    .state
                    .put(SERVICES, &place.sb, &key, record.clone());
                self.scale_task_sets(&place, &record).await?;
            }
            return Ok(OpOutput::json(
                json!({"service": self.service_view(&place, &record)}),
            ));
        }
        let mut redeploy = b["forceNewDeployment"] == true;
        if !b["desiredCount"].is_null() {
            record["desired"] = json!(Self::check_replicas(&b["desiredCount"])?);
        }
        if let Some(reference) = b["taskDefinition"].as_str() {
            let def = self.resolve(ctx, reference)?.body;
            self.check_pass(ctx, &def).await?;
            spec::containers(&place.sb, &def, &Value::Null)?;
            redeploy |= record["definition"] != def["taskDefinitionArn"];
            record["definition"] = def["taskDefinitionArn"].clone();
        } else if redeploy {
            let def = self.definition(&place, record["definition"].as_str().unwrap_or_default());
            self.check_pass(ctx, &def).await?;
        }
        for k in [
            "loadBalancers",
            "networkConfiguration",
            "deploymentConfiguration",
        ] {
            if !b[k].is_null() {
                record[k] = b[k].clone();
            }
        }
        if redeploy {
            record["deployment"] = json!(self.host.ids.uuid().simple().to_string());
        }
        record["updated"] = self.epoch();
        let compute = Compute::of(&self.host);
        if compute.available() {
            if !b["loadBalancers"].is_null() {
                let old = self
                    .host
                    .state
                    .get(SERVICES, &place.sb, &key)
                    .unwrap_or_default();
                for lb in old["loadBalancers"].as_array().into_iter().flatten() {
                    compute.unpublish(&place.sb, lb["targetGroupArn"].as_str().unwrap_or_default());
                }
            }
            self.apply_service(&place, &record).await?;
        } else if record["desired"].as_u64().unwrap_or(0) > 0 {
            return Err(Compute::unavailable());
        }
        {
            let _turn = crate::turn();
            let (_, mut current) = self.service(&place, &cluster, &b["service"])?;
            // Only what this request changed, over what others wrote meanwhile.
            if let (Some(now), Some(new), Some(old)) = (
                current.as_object_mut(),
                record.as_object(),
                read.as_object(),
            ) {
                for (k, v) in new {
                    if old.get(k) != Some(v) {
                        now.insert(k.clone(), v.clone());
                    }
                }
            }
            record = current;
            self.host
                .state
                .put(SERVICES, &place.sb, &key, record.clone());
        }
        Ok(OpOutput::json(
            json!({"service": self.service_view(&place, &record)}),
        ))
    }

    pub(crate) async fn delete_service(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let (key, mut record) = self.service(&place, &cluster, &b["service"])?;
        if record["desired"].as_u64().unwrap_or(0) > 0 && b["force"] != true {
            return Err(error(
                "InvalidParameterException",
                "The service cannot be stopped while it is scaled above 0.",
            ));
        }
        let name = text(&record["name"]);
        self.drop_task_sets(&place, &cluster, &name).await;
        Compute::of(&self.host)
            .delete(&place.sb, &place.service_workload(&cluster, &name))
            .await;
        {
            let _turn = crate::turn();
            record = self.service(&place, &cluster, &b["service"])?.1;
            record["status"] = json!("INACTIVE");
            record["desired"] = json!(0);
            self.host
                .state
                .put(SERVICES, &place.sb, &key, record.clone());
        }
        Ok(OpOutput::json(
            json!({"service": self.service_view(&place, &record)}),
        ))
    }

    pub(crate) fn describe_services(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &input.body["cluster"])?;
        let mut services = Vec::new();
        let mut failures = Vec::new();
        for w in input.body["services"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .take(10)
        {
            match self
                .host
                .state
                .get(SERVICES, &place.sb, &place.key(&cluster, short(w)))
            {
                Some(r) => services.push(self.service_view(&place, &r)),
                None => failures.push(json!({"arn": w, "reason": "MISSING"})),
            }
        }
        Ok(OpOutput::json(
            json!({"services": services, "failures": failures}),
        ))
    }

    pub(crate) fn list_services(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &input.body["cluster"])?;
        let arns: Vec<String> = self
            .service_records(&place, &cluster)
            .iter()
            .filter(|r| r["status"] == "ACTIVE")
            .map(|r| place.arn(&format!("service/{cluster}/{}", text(&r["name"]))))
            .collect();
        Ok(OpOutput::json(json!({"serviceArns": arns})))
    }

    /// A cluster with services or running tasks cannot be deleted.
    pub(crate) fn check_cluster_empty(
        &self,
        ctx: &RequestContext,
        cluster: &str,
    ) -> Result<(), CloudError> {
        let place = Place::of(ctx);
        let cluster = short(cluster);
        if !self.container_instances(&place, cluster).is_empty() {
            return Err(error(
                "ClusterContainsContainerInstancesException",
                "The Cluster cannot be deleted while Container Instances are active or draining.",
            ));
        }
        if self
            .service_records(&place, cluster)
            .iter()
            .any(|r| r["status"] == "ACTIVE")
        {
            return Err(error(
                "ClusterContainsServicesException",
                "The Cluster cannot be deleted while Services are active.",
            ));
        }
        let running = self
            .tasks(&place, cluster)
            .iter()
            .any(|(_, t, _)| t["desiredStatus"] == "RUNNING");
        if running {
            return Err(error(
                "ClusterContainsTasksException",
                "The Cluster cannot be deleted while Tasks are active.",
            ));
        }
        Ok(())
    }

    /// Starts again what the records of `sandboxes` ask to run.
    pub(crate) async fn resume(self: Arc<Self>, sandboxes: Vec<SandboxId>) {
        for sb in sandboxes {
            for (key, r) in self.host.state.list(SERVICES, &sb, "") {
                if r["status"] != "ACTIVE" || r["controller"] == "EXTERNAL" {
                    continue;
                }
                let place = Place::from_record(&sb, &r);
                // What ran for the state that was replaced stops.
                let workload = place.service_workload(&text(&r["cluster"]), &text(&r["name"]));
                Compute::of(&self.host).delete(&sb, &workload).await;
                if let Err(e) = self.apply_service(&place, &r).await {
                    tracing::warn!(service = %key, "ECS service not resumed: {e}");
                }
            }
            self.resume_task_sets(&sb).await;
            for (key, r) in self.host.state.list(TASKS, &sb, "") {
                if r["desired"] != "RUNNING" || !r["final"].is_null() {
                    continue;
                }
                let place = Place::from_record(&sb, &r);
                let cluster = text(&r["cluster"]);
                let id = short(&key).to_string();
                let def = self.definition(&place, r["definition"].as_str().unwrap_or_default());
                let started = match self
                    .workload(&place, &cluster, &def, &r["overrides"], Some(key.clone()))
                    .await
                {
                    Ok(spec) => Compute::of(&self.host)
                        .run_job(&place.sb, &place.task_workload(&cluster, &id), spec)
                        .await
                        .map(drop),
                    Err(e) => Err(e),
                };
                if let Err(e) = started {
                    tracing::warn!(task = %key, "ECS task not resumed: {e}");
                }
            }
        }
    }
}
