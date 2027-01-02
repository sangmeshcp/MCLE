//! Moves jobs from SUBMITTED to a finished state: dependencies, compute environment capacity,
//! queue priority and fair share, containers, logs, retries and timeouts.

use crate::{jobs::finished, short, spec, text, Batch, Place};
use mcle_cloud_aws::sessions;
use mcle_cloud_aws::targets::{invoke, resource_id, role_principal, As, Call};
use mcle_engine_compute::{
    Compute, ComputeEngine, InstanceStatus, Observer, Phase, Restart, Served, WorkloadSpec,
};
use mcle_sdk::Principal;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

const TICK: Duration = Duration::from_millis(100);
const CREDENTIALS_SECONDS: i64 = 12 * 3600;

#[derive(Default)]
pub(crate) struct Waiting {
    /// Who submitted each unfinished job; logs are written as them where the job has no role.
    submitters: Mutex<HashMap<String, Principal>>,
    /// Places with a task that keeps looking at their jobs.
    ticking: Mutex<BTreeSet<Place>>,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Waiting {
    pub(crate) fn remember(&self, job: &str, principal: Principal) {
        locked(&self.submitters).insert(job.to_string(), principal);
    }
}

/// The compute workload of a job's current attempt.
pub(crate) fn workload(place: &Place, job: &Value) -> String {
    let attempt = job["attempts"].as_array().map_or(0, Vec::len);
    format!(
        "batch/{}/{}/{}/{attempt}",
        place.account,
        place.region,
        text(&job["jobId"])
    )
}

/// Whether `job` runs on Fargate.
fn fargate(job: &Value) -> bool {
    job["platformCapabilities"]
        .as_array()
        .is_some_and(|p| p.iter().any(|c| c == "FARGATE"))
}

/// The weight factor of a share: a lower one gets more of the queue.
fn weight(policy: &Value, share: &str) -> f64 {
    policy["fairsharePolicy"]["shareDistribution"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|d| {
            let id = text(&d["shareIdentifier"]);
            match id.strip_suffix('*') {
                Some(start) => share.starts_with(start),
                None => id == share,
            }
        })
        .and_then(|d| d["weightFactor"].as_f64())
        .unwrap_or(1.0)
}

fn vcpus(job: &Value) -> u64 {
    job["container"]["vcpus"].as_u64().unwrap_or(1)
}

fn active(job: &Value) -> bool {
    job["status"] == "STARTING" || job["status"] == "RUNNING"
}

impl Batch {
    /// Does what can be done now, and keeps looking while jobs are unfinished.
    pub(crate) async fn pump(self: &Arc<Self>, place: &Place) {
        self.step(place).await;
        let unfinished = self
            .all_jobs(place)
            .iter()
            .any(|j| !finished(j) && !j["arrayProperties"]["size"].is_u64());
        if unfinished && locked(&self.waiting.ticking).insert(place.clone()) {
            tokio::spawn(tick(Arc::downgrade(self), place.clone()));
        }
    }

    async fn step(self: &Arc<Self>, place: &Place) {
        for job in self.schedule(place) {
            self.start(place, job).await;
        }
    }

    /// Settles dependencies and timeouts, and marks STARTING the jobs there is room for.
    fn schedule(&self, place: &Place) -> Vec<Value> {
        let _guard = self.lock();
        let compute = Compute::of(&self.host);
        let mut jobs: Vec<Value> = self.all_jobs(place);
        jobs.retain(|j| !j["arrayProperties"]["size"].is_u64());
        let mut status: HashMap<String, String> = self
            .all_jobs(place)
            .iter()
            .map(|j| (text(&j["jobId"]).into(), text(&j["status"]).into()))
            .collect();
        // An array job is finished when its children are.
        for j in self.all_jobs(place) {
            if j["arrayProperties"]["size"].is_u64() {
                let id = text(&j["jobId"]);
                let children = self.children(place, id);
                let all = |s: &str| children.iter().all(|c| c["status"] == s);
                let summary = if all("SUCCEEDED") {
                    "SUCCEEDED"
                } else if children.iter().all(finished) {
                    "FAILED"
                } else {
                    "PENDING"
                };
                status.insert(id.into(), summary.into());
            }
        }

        for job in &mut jobs {
            if finished(job) {
                continue;
            }
            let before = job.clone();
            if active(job) {
                self.watch(&compute, place, job);
            } else {
                let mut waiting = false;
                for d in job["dependsOn"].as_array().cloned().unwrap_or_default() {
                    match status.get(text(&d["jobId"])).map(String::as_str) {
                        Some("SUCCEEDED") => {}
                        Some("FAILED") | None => {
                            job["status"] = json!("FAILED");
                            job["statusReason"] = json!("Dependent Job failed");
                            job["stoppedAt"] = json!(self.now_ms());
                            break;
                        }
                        Some(_) => waiting = true,
                    }
                }
                if job["status"] != "FAILED" {
                    job["status"] = json!(if waiting { "PENDING" } else { "RUNNABLE" });
                }
            }
            if *job != before {
                let _ = self.save_job(place, job);
            }
        }

        let mut queues: Vec<Value> = self
            .queues
            .list(&place.sb, &place.prefix())
            .into_iter()
            .map(|(_, q)| q)
            .filter(|q| q["state"] == "ENABLED")
            .collect();
        queues.sort_by_key(|q| std::cmp::Reverse(q["priority"].as_u64()));
        // vCPUs in use, by compute environment.
        let mut used: BTreeMap<String, u64> = BTreeMap::new();
        for job in jobs.iter().filter(|j| active(j)) {
            *used.entry(text(&job["_environment"]).into()).or_default() += vcpus(job);
        }

        let mut chosen = Vec::new();
        for queue in &queues {
            let policy = queue["schedulingPolicyArn"].as_str().and_then(|arn| {
                let name = short(arn, "scheduling-policy");
                self.policies.get(&place.sb, &place.key(name))
            });
            let mut environments: Vec<Value> = queue["computeEnvironmentOrder"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            environments.sort_by_key(|e| e["order"].as_u64());
            let mut runnable: Vec<Value> = jobs
                .iter()
                .filter(|j| j["status"] == "RUNNABLE" && j["jobQueue"] == queue["jobQueueArn"])
                .cloned()
                .collect();
            runnable.sort_by_key(|j| {
                (
                    j["createdAt"].as_u64(),
                    j["arrayProperties"]["index"].as_u64(),
                )
            });
            while !runnable.is_empty() {
                // vCPUs held by each share of this queue.
                let mut shares: BTreeMap<String, u64> = BTreeMap::new();
                for j in jobs
                    .iter()
                    .filter(|j| active(j) && j["jobQueue"] == queue["jobQueueArn"])
                {
                    *shares
                        .entry(text(&j["shareIdentifier"]).into())
                        .or_default() += vcpus(j);
                }
                let at = match &policy {
                    None => 0,
                    Some(policy) => runnable
                        .iter()
                        .enumerate()
                        .min_by(|(_, a), (_, b)| {
                            let cost = |j: &Value| {
                                let share = text(&j["shareIdentifier"]);
                                shares.get(share).copied().unwrap_or(0) as f64
                                    * weight(policy, share)
                            };
                            cost(a).total_cmp(&cost(b)).then_with(|| {
                                b["schedulingPriority"]
                                    .as_u64()
                                    .cmp(&a["schedulingPriority"].as_u64())
                            })
                        })
                        .map_or(0, |(i, _)| i),
                };
                let mut job = runnable.remove(at);
                let reservation = policy
                    .as_ref()
                    .and_then(|p| p["fairsharePolicy"]["computeReservation"].as_u64())
                    .unwrap_or(0);
                let mut holding: HashSet<&str> = shares.keys().map(String::as_str).collect();
                holding.insert(text(&job["shareIdentifier"]));
                if !self.can_take(place, &job) {
                    continue;
                }
                let Some(environment) = environments.iter().find_map(|e| {
                    let arn = text(&e["computeEnvironment"]);
                    let name = short(arn, "compute-environment");
                    let env = self.environments.get(&place.sb, &place.key(name))?;
                    let kind = text(&env["computeResources"]["type"]);
                    if env["state"] != "ENABLED"
                        || env["type"] != "MANAGED"
                        || kind.starts_with("FARGATE") != fargate(&job)
                    {
                        return None;
                    }
                    let max = env["computeResources"]["maxvCpus"].as_u64().unwrap_or(0);
                    // Capacity kept free for shares that have nothing running.
                    let reserved = match reservation {
                        0 => 0,
                        r => (max as f64 * (r as f64 / 100.0).powi(holding.len() as i32)) as u64,
                    };
                    let busy = used.get(arn).copied().unwrap_or(0);
                    (busy + vcpus(&job) <= max.saturating_sub(reserved)).then(|| arn.to_string())
                }) else {
                    continue;
                };
                *used.entry(environment.clone()).or_default() += vcpus(&job);
                job["status"] = json!("STARTING");
                job["_environment"] = json!(environment);
                let _ = self.save_job(place, &job);
                self.consume(place, &job, false);
                if let Some(j) = jobs.iter_mut().find(|j| j["jobId"] == job["jobId"]) {
                    *j = job.clone();
                }
                chosen.push(job);
            }
        }
        chosen
    }

    /// Follows a started job: RUNNING once its container is, and stopped when it runs too long.
    fn watch(&self, compute: &Compute, place: &Place, job: &mut Value) {
        let key = workload(place, job);
        let Some(status) = compute.status(&place.sb, &key) else {
            // Nothing holds it: MCLE restarted or the state was reset.
            if job["_launched"] == true {
                job["status"] = json!("FAILED");
                job["statusReason"] = json!("Host EC2 instance terminated.");
                job["stoppedAt"] = json!(self.now_ms());
            }
            return;
        };
        let Some(instance) = status.instances.last() else {
            return;
        };
        if instance.phase == Phase::Running {
            job["status"] = json!("RUNNING");
            if job["_started"].is_null() {
                job["_started"] = json!(self.now_ms());
                job["startedAt"] = job["_started"].clone();
            }
        }
        let limit = job["timeout"]["attemptDurationSeconds"].as_u64();
        if let (Some(limit), Some(started)) = (limit, job["_started"].as_u64()) {
            if job["_stop"].is_null() && self.now_ms() > started + limit * 1000 {
                job["_stop"] = json!("Job attempt duration exceeded timeout");
                compute.stop(&place.sb, &key);
            }
        }
    }

    async fn start(self: &Arc<Self>, place: &Place, job: Value) {
        let id = text(&job["jobId"]).to_string();
        let key = workload(place, &job);
        let compute = Compute::of(&self.host);
        let spec = self.workload_spec(place, &job);
        let result = compute.run_job(&place.sb, &key, spec).await;
        let _guard = self.lock();
        let Some(mut current) = self.job(place, &id) else {
            return;
        };
        match result {
            Ok(_) => {
                current["_launched"] = json!(true);
                // Terminated while it was being started.
                if !current["_stop"].is_null() {
                    compute.stop(&place.sb, &key);
                }
            }
            Err(e) => {
                tracing::debug!(job = %id, "batch: {e}");
                if current["status"] == "STARTING" {
                    current["status"] = json!("RUNNABLE");
                    current["statusReason"] = json!(e.message);
                    self.consume(place, &current, true);
                }
            }
        }
        let _ = self.save_job(place, &current);
    }

    fn workload_spec(self: &Arc<Self>, place: &Place, job: &Value) -> WorkloadSpec {
        let id = text(&job["jobId"]);
        let detail = &job["container"];
        let queue = short(text(&job["jobQueue"]), "job-queue");
        let environment = short(text(&job["_environment"]), "compute-environment");
        let attempt = job["attempts"].as_array().map_or(0, Vec::len) + 1;
        let mut env: BTreeMap<String, String> = [
            ("AWS_BATCH_JOB_ID", id.to_string()),
            ("AWS_BATCH_JOB_ATTEMPT", attempt.to_string()),
            ("AWS_BATCH_JQ_NAME", queue.to_string()),
            ("AWS_BATCH_CE_NAME", environment.to_string()),
            ("AWS_REGION", place.region.clone()),
            ("AWS_DEFAULT_REGION", place.region.clone()),
            ("AWS_ENDPOINT_URL", self.host.config().public_base_url),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        if let Some(index) = job["arrayProperties"]["index"].as_u64() {
            env.insert("AWS_BATCH_JOB_ARRAY_INDEX".into(), index.to_string());
        }
        let session = self.host.ids.uuid().simple().to_string();
        let arn = text(&job["jobArn"]);
        let role = |name: &str| detail[name].as_str().filter(|r| !r.is_empty());
        let mut served = Vec::new();
        if let Some(role) = role("jobRoleArn") {
            let account = role.split(':').nth(4).filter(|a| !a.is_empty());
            let account = account.unwrap_or(&place.account);
            let name = role.rsplit('/').next().unwrap_or(role);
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
            // SDKs refuse a credentials URL off the loopback, so they are also given directly.
            env.insert("AWS_ACCESS_KEY_ID".into(), s.access_key_id);
            env.insert("AWS_SECRET_ACCESS_KEY".into(), s.secret_access_key);
            env.insert("AWS_SESSION_TOKEN".into(), s.session_token);
        }
        let principal = role("executionRoleArn")
            .or_else(|| role("jobRoleArn"))
            .map(|r| role_principal(r, "ecs-tasks", &session, arn))
            .or_else(|| locked(&self.waiting.submitters).get(id).cloned());
        let options = &detail["logConfiguration"]["options"];
        let definition = short(text(&job["jobDefinition"]), "job-definition");
        let prefix = options["awslogs-stream-prefix"]
            .as_str()
            .unwrap_or_else(|| definition.split(':').next().unwrap_or(definition));
        WorkloadSpec {
            containers: vec![spec::container(&place.sb, detail, env)],
            replicas: 1,
            restart: Restart::Never,
            served,
            observer: Some(Arc::new(Watch {
                batch: Arc::downgrade(self),
                place: place.clone(),
                job: id.to_string(),
                workload: workload(place, job),
                group: options["awslogs-group"]
                    .as_str()
                    .unwrap_or("/aws/batch/job")
                    .to_string(),
                prefix: format!("{prefix}/default"),
                region: options["awslogs-region"]
                    .as_str()
                    .unwrap_or(&place.region)
                    .to_string(),
                principal,
                stream: Mutex::default(),
            })),
            ..Default::default()
        }
    }

    /// Records how an attempt ended, and tries again where the job's retry strategy says so.
    fn attempt_ended(&self, watch: &Watch, status: &InstanceStatus) {
        let _guard = self.lock();
        let place = &watch.place;
        let Some(mut job) = self.job(place, &watch.job) else {
            return;
        };
        if finished(&job) || workload(place, &job) != watch.workload {
            return;
        }
        let code = status.exit_codes.first().map(|(_, c)| *c);
        let stopped_by_us = job["_stop"].as_str().map(str::to_string);
        let ok = stopped_by_us.is_none() && code == Some(0);
        let reason = match (&stopped_by_us, code) {
            (Some(r), _) => r.clone(),
            (None, Some(_)) => "Essential container in task exited".into(),
            (None, None) => "Task failed to start".into(),
        };
        let mut container = json!({});
        if let Some(code) = code {
            container["exitCode"] = json!(code);
        }
        if let Some(r) = &status.reason {
            container["reason"] = json!(r);
        }
        if let Some(stream) = locked(&watch.stream).clone() {
            container["logStreamName"] = json!(stream);
        }
        for (k, v) in container.as_object().into_iter().flatten() {
            job["container"][k] = v.clone();
        }
        let now = self.now_ms();
        let mut attempt = json!({"container": container, "stoppedAt": now, "statusReason": reason});
        if !job["_started"].is_null() {
            attempt["startedAt"] = job["_started"].clone();
        }
        let mut attempts = job["attempts"].as_array().cloned().unwrap_or_default();
        attempts.push(attempt);
        let allowed = job["retryStrategy"]["attempts"].as_u64().unwrap_or(1);
        let again = !ok
            && job["isTerminated"] != true
            && (attempts.len() as u64) < allowed
            && retries(
                &job["retryStrategy"],
                &reason,
                status.reason.as_deref().unwrap_or_default(),
                code,
            );
        job["attempts"] = json!(attempts);
        if let Some(all) = job.as_object_mut() {
            for k in ["_stop", "_started", "_launched", "_environment"] {
                all.remove(k);
            }
        }
        if again {
            job["status"] = json!("RUNNABLE");
        } else {
            job["status"] = json!(if ok { "SUCCEEDED" } else { "FAILED" });
            job["statusReason"] = json!(reason);
            job["stoppedAt"] = json!(now);
            locked(&self.waiting.submitters).remove(&watch.job);
        }
        let _ = self.save_job(place, &job);
    }
}

/// What `evaluateOnExit` says about a failed attempt; the first rule that matches decides, and
/// where none does the job is retried.
fn retries(strategy: &Value, status_reason: &str, reason: &str, code: Option<i32>) -> bool {
    let matches = |pattern: &Value, value: &str| {
        pattern.as_str().is_none_or(|p| match p.strip_suffix('*') {
            Some(start) => value.starts_with(start),
            None => value == p,
        })
    };
    let code = code.map(|c| c.to_string()).unwrap_or_default();
    strategy["evaluateOnExit"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| {
            matches(&r["onStatusReason"], status_reason)
                && matches(&r["onReason"], reason)
                && matches(&r["onExitCode"], &code)
        })
        .is_none_or(|r| text(&r["action"]).eq_ignore_ascii_case("RETRY"))
}

fn tick(batch: Weak<Batch>, place: Place) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        loop {
            tokio::time::sleep(TICK).await;
            let Some(batch) = batch.upgrade() else { return };
            batch.step(&place).await;
            let mut ticking = locked(&batch.waiting.ticking);
            let unfinished = batch
                .all_jobs(&place)
                .iter()
                .any(|j| !finished(j) && !j["arrayProperties"]["size"].is_u64());
            if !unfinished {
                ticking.remove(&place);
                return;
            }
        }
    })
}

/// Sends what a job writes to CloudWatch Logs, and records how its attempt ended.
struct Watch {
    batch: Weak<Batch>,
    place: Place,
    job: String,
    workload: String,
    group: String,
    prefix: String,
    region: String,
    principal: Option<Principal>,
    /// The log stream, once there is one.
    stream: Mutex<Option<String>>,
}

#[async_trait::async_trait]
impl Observer for Watch {
    async fn log(&self, instance: &str, _container: &str, lines: Vec<String>) {
        let (Some(batch), Some(principal)) = (self.batch.upgrade(), &self.principal) else {
            return;
        };
        let stream = format!("{}/{instance}", self.prefix);
        let new = locked(&self.stream).replace(stream.clone()).is_none();
        let arn = format!(
            "arn:aws:logs:{}:{}:log-group:{}",
            self.region, self.place.account, self.group
        );
        let send = |op: &'static str, body: Value| {
            invoke(
                &batch.host,
                As {
                    sandbox: &self.place.sb,
                    principal: principal.clone(),
                    origin: resource_id(&self.place.arn(&format!("job/{}", self.job))),
                    depth: 1,
                },
                &arn,
                Call::new("logs", op, body),
            )
        };
        if new {
            // An existing group is not an error.
            let _ = send("CreateLogGroup", json!({"logGroupName": self.group})).await;
            let body = json!({"logGroupName": self.group, "logStreamName": stream});
            if let Err(e) = send("CreateLogStream", body).await {
                tracing::debug!("awslogs: {e}");
            }
        }
        let now = batch.now_ms();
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
                b.push(json!({"timestamp": now, "message": message}));
            }
        }
        for events in batches.into_iter().filter(|b| !b.is_empty()) {
            let body =
                json!({"logGroupName": self.group, "logStreamName": stream, "logEvents": events});
            if let Err(e) = send("PutLogEvents", body).await {
                tracing::warn!(group = %self.group, "awslogs: {e}");
            }
        }
    }

    async fn stopped(&self, status: &InstanceStatus) {
        let Some(batch) = self.batch.upgrade() else {
            return;
        };
        batch.attempt_ended(self, status);
        Compute::of(&batch.host)
            .delete(&self.place.sb, &self.workload)
            .await;
        batch.step(&self.place).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_matching_rule_decides_a_retry() {
        let s = json!({"evaluateOnExit": [
            {"onExitCode": "1*", "action": "EXIT"},
            {"onStatusReason": "Host EC2*", "action": "RETRY"},
        ]});
        assert!(!retries(&s, "Essential", "", Some(137)));
        assert!(retries(&s, "Host EC2 instance terminated.", "", None));
        assert!(retries(&s, "Essential", "", Some(2)));
        assert!(retries(&json!({}), "Essential", "", Some(1)));
    }

    #[test]
    fn a_share_takes_the_weight_of_its_prefix() {
        let p = json!({"fairsharePolicy": {"shareDistribution": [
            {"shareIdentifier": "team*", "weightFactor": 0.5},
        ]}});
        assert_eq!(weight(&p, "teamA"), 0.5);
        assert_eq!(weight(&p, "other"), 1.0);
    }
}
