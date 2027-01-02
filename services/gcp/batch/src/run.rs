//! Follows each unfinished job: starts its tasks, retries and times them out, writes their
//! output to Cloud Logging and keeps the job's status.

use crate::{spec, Batch};
use mcle_cloud_gcp::ts;
use mcle_engine_compute::{Compute, ComputeEngine, InstanceStatus, Observer, Phase};
use mcle_engine_telemetry::{NewEvent, Telemetry, SCOPE};
use mcle_sdk::{CloudError, Host, SandboxId};
use serde_json::{json, Value};
use std::sync::{Arc, Weak};
use std::time::Duration;

const TICK: Duration = Duration::from_millis(100);
/// The exit codes Batch reserves for an attempt that did not end by itself.
const VM_LOST: i32 = 50002;
const TIMED_OUT: i32 = 50005;
const NOT_STARTED: i32 = 50001;

pub(crate) fn finished(job: &Value) -> bool {
    matches!(
        job["status"]["state"].as_str(),
        Some("SUCCEEDED" | "FAILED" | "CANCELLED")
    )
}

/// The index in a task's resource name.
pub(crate) fn index(task: &str) -> u64 {
    task.rsplit('/')
        .next()
        .and_then(|i| i.parse().ok())
        .unwrap_or_default()
}

fn attempt(task: &Value) -> u64 {
    task["_attempt"].as_u64().unwrap_or(0)
}

/// The compute workload of a task's current attempt.
fn workload(job: &Value, task_name: &str, task: &Value) -> String {
    format!(
        "gcpbatch/{}/{}/{}",
        job["uid"].as_str().unwrap_or_default(),
        index(task_name),
        attempt(task)
    )
}

fn nanos(at: &Value) -> Option<i64> {
    at.as_i64()
}

impl Batch {
    /// Keeps following the job `name` until it is finished or gone.
    pub(crate) fn drive(self: &Arc<Self>, sb: SandboxId, name: String) {
        let key = (sb, name);
        if locked(&self.driven).insert(key.clone()) {
            tokio::spawn(follow(Arc::downgrade(self), key));
        }
    }

    fn now_nanos(&self) -> i64 {
        i64::try_from(self.host.clock.now().unix_timestamp_nanos()).unwrap_or(i64::MAX)
    }

    pub(crate) fn set_state(&self, job: &mut Value, state: &str) {
        if job["status"]["state"] == state {
            return;
        }
        let now = ts(self.host.clock.now());
        job["status"]["state"] = json!(state);
        job["updateTime"] = json!(now);
        if let Some(events) = job["status"]["statusEvents"].as_array_mut() {
            events.push(json!({"type": "STATUS_CHANGED",
                "description": format!("Job state is set to {state}."), "eventTime": now}));
        }
        if state == "RUNNING" {
            job["_running"] = json!(self.now_nanos());
        }
    }

    /// Counts the tasks by state, and how long the job has run.
    pub(crate) fn count(&self, sb: &SandboxId, name: &str, job: &mut Value) {
        let mut counts = serde_json::Map::new();
        for (_, task) in self
            .tasks
            .list(sb, &format!("{name}/taskGroups/group0/tasks"))
        {
            let state = task["status"]["state"].as_str().unwrap_or_default();
            let before = counts
                .get(state)
                .and_then(Value::as_str)
                .and_then(|n| n.parse::<u64>().ok())
                .unwrap_or(0);
            counts.insert(state.into(), json!((before + 1).to_string()));
        }
        job["status"]["taskGroups"]["group0"]["counts"] = Value::Object(counts);
        if let Some(since) = nanos(&job["_running"]) {
            let seconds = (self.now_nanos() - since).max(0) as f64 / 1e9;
            job["status"]["runDuration"] = json!(format!("{seconds:.3}s"));
        }
    }

    fn set_task(&self, task: &mut Value, state: &str, what: &str, code: Option<i32>) {
        let mut event = json!({"type": "STATUS_CHANGED", "taskState": state,
            "description": what, "eventTime": ts(self.host.clock.now())});
        if let Some(code) = code {
            event["taskExecution"] = json!({"exitCode": code});
        }
        task["status"]["state"] = json!(state);
        if let Some(events) = task["status"]["statusEvents"].as_array_mut() {
            events.push(event);
        }
    }

    /// Marks what is left of a job that is cancelled or deleted, and returns the workloads to
    /// remove.
    pub(crate) fn stop_tasks(
        &self,
        sb: &SandboxId,
        name: &str,
        job: &Value,
    ) -> Result<Vec<String>, CloudError> {
        let mut running = Vec::new();
        for (task_name, mut task) in self
            .tasks
            .list(sb, &format!("{name}/taskGroups/group0/tasks"))
        {
            let state = task["status"]["state"].as_str().unwrap_or_default();
            match state {
                "SUCCEEDED" | "FAILED" => continue,
                "ASSIGNED" | "RUNNING" => {
                    running.push(workload(job, &task_name, &task));
                    self.set_task(&mut task, "FAILED", "The job was cancelled.", None);
                }
                _ => self.set_task(&mut task, "UNEXECUTED", "The job was cancelled.", None),
            }
            self.tasks.put(sb, &task_name, &task)?;
        }
        Ok(running)
    }

    /// Looks at one job once; `false` when there is nothing left to follow.
    async fn step(self: &Arc<Self>, sb: &SandboxId, name: &str) -> bool {
        let compute = Compute::of(&self.host);
        let (start, done) = {
            let _guard = self.jobs.lock();
            let Some(mut job) = self.jobs.get(sb, name) else {
                return false;
            };
            if finished(&job) {
                return false;
            }
            let before = job.clone();
            let mut tasks = self
                .tasks
                .list(sb, &format!("{name}/taskGroups/group0/tasks"));
            tasks.sort_by_key(|(n, _)| index(n));
            let mut active = 0;
            let mut done = Vec::new();
            for (task_name, task) in &mut tasks {
                let state = task["status"]["state"].as_str().unwrap_or_default();
                if state != "ASSIGNED" && state != "RUNNING" {
                    continue;
                }
                let was = task.clone();
                let key = workload(&job, task_name, task);
                if self.watch(&compute, sb, &job, &key, task) {
                    done.push(key);
                }
                if matches!(
                    task["status"]["state"].as_str(),
                    Some("ASSIGNED" | "RUNNING")
                ) {
                    active += 1;
                }
                if *task != was {
                    let _ = self.tasks.put(sb, task_name, task);
                }
            }
            let mut start = Vec::new();
            for (task_name, task) in &mut tasks {
                if active >= spec::parallelism(&job) {
                    break;
                }
                if task["status"]["state"] != "PENDING" {
                    continue;
                }
                self.set_task(task, "ASSIGNED", "The task is assigned.", None);
                task["_since"] = Value::Null;
                let _ = self.tasks.put(sb, task_name, task);
                start.push((task_name.clone(), task.clone()));
                active += 1;
            }
            let states: Vec<&str> = tasks
                .iter()
                .map(|(_, t)| t["status"]["state"].as_str().unwrap_or_default())
                .collect();
            if states.contains(&"RUNNING") {
                self.set_state(&mut job, "RUNNING");
            }
            if states.iter().all(|s| matches!(*s, "SUCCEEDED" | "FAILED")) {
                let ok = states.iter().all(|s| *s == "SUCCEEDED");
                if job["status"]["state"] == "QUEUED" {
                    self.set_state(&mut job, "SCHEDULED");
                }
                self.set_state(&mut job, if ok { "SUCCEEDED" } else { "FAILED" });
            }
            self.count(sb, name, &mut job);
            if job != before {
                let _ = self.jobs.put(sb, name, &job);
            }
            let start: Vec<_> = start
                .into_iter()
                .map(|(task_name, task)| {
                    let mut w = spec::workload(sb, name, &job, index(&task_name), attempt(&task));
                    w.observer = Some(Arc::new(Logs::new(&self.host, sb, &job, &task_name)));
                    let key = workload(&job, &task_name, &task);
                    (task_name, key, w)
                })
                .collect();
            (start, done)
        };
        for key in done {
            compute.delete(sb, &key).await;
        }
        for (task_name, key, w) in start {
            let result = compute.run_job(sb, &key, w).await;
            let _guard = self.jobs.lock();
            let Some(mut task) = self.tasks.get(sb, &task_name) else {
                compute.stop(sb, &key);
                continue;
            };
            match result {
                // Cancelled while it was being started.
                Ok(_) if task["status"]["state"] != "ASSIGNED" => compute.stop(sb, &key),
                Ok(_) => task["_since"] = json!(self.now_nanos()),
                // No room now: it is tried again.
                Err(e) => {
                    tracing::debug!(task = %task_name, "batch: {e}");
                    if task["status"]["state"] == "ASSIGNED" {
                        task["status"]["state"] = json!("PENDING");
                    }
                }
            }
            let _ = self.tasks.put(sb, &task_name, &task);
        }
        true
    }

    /// Follows one started attempt; `true` once its workload can be removed.
    fn watch(
        &self,
        compute: &Compute,
        sb: &SandboxId,
        job: &Value,
        key: &str,
        task: &mut Value,
    ) -> bool {
        let Some(started) = nanos(&task["_since"]) else {
            // Still being started.
            return false;
        };
        let Some(status) = compute.status(sb, key) else {
            // Nothing holds it: MCLE restarted or the state was reset.
            self.ended(job, task, VM_LOST);
            return true;
        };
        let Some(instance) = status.instances.last() else {
            return false;
        };
        match instance.phase {
            Phase::Pending => {}
            Phase::Running => {
                if task["status"]["state"] == "ASSIGNED" {
                    self.set_task(task, "RUNNING", "The task is running.", None);
                }
            }
            Phase::Stopped => {
                let code = match instance.exit_codes.first() {
                    Some((_, code)) => *code,
                    None => NOT_STARTED,
                };
                let code = match task["_timedOut"].as_bool() {
                    Some(true) => TIMED_OUT,
                    _ => code,
                };
                // A task that ran too briefly to be seen running still ran.
                if task["status"]["state"] == "ASSIGNED" && code != NOT_STARTED {
                    self.set_task(task, "RUNNING", "The task is running.", None);
                }
                self.ended(job, task, code);
                return true;
            }
        }
        let limit = i64::try_from(spec::time_limit(job).as_nanos()).unwrap_or(i64::MAX);
        if task["_timedOut"] != true && self.now_nanos().saturating_sub(started) > limit {
            task["_timedOut"] = json!(true);
            compute.stop(sb, key);
        }
        false
    }

    fn ended(&self, job: &Value, task: &mut Value, code: i32) {
        let ok = code == 0 || (code < NOT_STARTED && spec::ignores_exit(job));
        let again = !ok && attempt(task) < spec::max_retries(job) && spec::retries(job, code);
        let what = format!("The task exited with code {code}.");
        if let Some(o) = task.as_object_mut() {
            o.remove("_since");
            o.remove("_timedOut");
        }
        match (ok, again) {
            (true, _) => self.set_task(task, "SUCCEEDED", &what, Some(code)),
            (false, false) => self.set_task(task, "FAILED", &what, Some(code)),
            (false, true) => {
                task["_attempt"] = json!(attempt(task) + 1);
                self.set_task(task, "PENDING", &what, Some(code));
            }
        }
    }
}

fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

async fn follow(batch: Weak<Batch>, key: (SandboxId, String)) {
    loop {
        let Some(batch) = batch.upgrade() else { return };
        if !batch.step(&key.0, &key.1).await {
            locked(&batch.driven).remove(&key);
            return;
        }
        drop(batch);
        tokio::time::sleep(TICK).await;
    }
}

/// Writes what a task prints to the log `batch_task_logs`, where the job asks for Cloud Logging.
struct Logs {
    telemetry: Telemetry,
    clock: Arc<dyn mcle_sdk::Clock>,
    sandbox: SandboxId,
    project: String,
    on: bool,
    job_uid: String,
    task: String,
    location: String,
}

impl Logs {
    fn new(host: &Host, sb: &SandboxId, job: &Value, task_name: &str) -> Logs {
        let mut parts = task_name.split('/');
        let project = parts.nth(1).unwrap_or_default().to_string();
        let location = parts.nth(1).unwrap_or_default().to_string();
        let uid = job["uid"].as_str().unwrap_or_default().to_string();
        Logs {
            telemetry: Telemetry::new(host),
            clock: host.clock.clone(),
            sandbox: sb.clone(),
            project,
            location,
            on: spec::logs_to_cloud_logging(job),
            task: format!("task/{uid}-group0-{}/0/0", index(task_name)),
            job_uid: uid,
        }
    }
}

#[async_trait::async_trait]
impl Observer for Logs {
    async fn log(&self, _instance: &str, _container: &str, lines: Vec<String>) {
        if !self.on {
            return;
        }
        let now = self.clock.now();
        let time_ms = (now.unix_timestamp_nanos() / 1_000_000) as i64;
        let events: Vec<_> = lines
            .into_iter()
            .map(|line| NewEvent {
                time_ms,
                fields: json!({
                    "logName": format!("projects/{}/logs/batch_task_logs", self.project),
                    "resource": {"type": "batch.googleapis.com/Job", "labels": {
                        "resource_container": format!("projects/{}", self.project),
                        "location": self.location, "job_id": self.job_uid}},
                    "labels": {"job_uid": self.job_uid, "task_id": self.task},
                    "textPayload": line, "severity": "INFO",
                    "timestamp": ts(now), "receiveTimestamp": ts(now),
                }),
                message: line,
            })
            .collect();
        let group = format!("projects/{}{SCOPE}batch_task_logs", self.project);
        if let Err(e) = self.telemetry.append(
            &self.sandbox,
            &group,
            "batch.googleapis.com/Job",
            events,
            true,
        ) {
            tracing::warn!(%group, "batch logs: {e:?}");
        }
    }

    async fn stopped(&self, _status: &InstanceStatus) {}
}
