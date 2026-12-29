use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_pubsub::{Push, Pusher, Retry};
use mcle_sdk::{CloudError, Host, OpInput, RequestContext, SandboxId, Store};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub(crate) fn not_found(name: &str) -> CloudError {
    CloudError::not_found(format!("Requested entity was not found. ({name})"))
        .with_code("NOT_FOUND")
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("INVALID_ARGUMENT")
}

/// Seconds in a protobuf duration such as `"0.100s"`.
fn seconds(v: &Value) -> Option<f64> {
    v.as_str()?.strip_suffix('s')?.parse().ok()
}

fn queue_of(task: &str) -> &str {
    task.rsplit_once("/tasks/").map_or(task, |(q, _)| q)
}

/// A task as answered: `BASIC` leaves out the request body.
fn view(task: &Value, full: bool) -> Value {
    let mut t = task.clone();
    if !full {
        if let Some(r) = t["httpRequest"].as_object_mut() {
            r.remove("body");
        }
        t["view"] = json!("BASIC");
    } else {
        t["view"] = json!("FULL");
    }
    t
}

fn full(body: &Value) -> bool {
    matches!(body["responseView"].as_str(), Some("FULL")) || body["responseView"] == json!(2)
}

/// Tasks by name, and their dispatch.
#[derive(Clone)]
pub(crate) struct Tasks {
    tasks: Store<Value>,
    queues: CrudEngine,
    pusher: Pusher,
    host: Host,
    running: Arc<Mutex<HashSet<String>>>,
    /// Raised when state is replaced; dispatchers started before then stop.
    generation: Arc<AtomicU64>,
}

impl Tasks {
    pub(crate) fn new(host: &Host) -> Self {
        Tasks {
            tasks: Store::new(host.state.clone(), "cloudtasks-tasks"),
            queues: CrudEngine::new(host),
            pusher: Pusher::new(host, "cloudtasks"),
            host: host.clone(),
            running: Arc::default(),
            generation: Arc::default(),
        }
    }

    fn ts(&self, t: OffsetDateTime) -> String {
        t.format(&Rfc3339).unwrap_or_default()
    }

    fn queue_record(&self, sb: &SandboxId, name: &str) -> Option<Value> {
        self.queues.get(sb, "queue", name).map(|r| r.body)
    }

    pub(crate) fn task_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        match op {
            "projects.locations.queues.tasks.create" => {
                if self.queue_record(sb, name).is_none() {
                    return Err(not_found(name));
                }
                let t = self.create(sb, name, &input.body["task"])?;
                Ok(view(&t, full(&input.body)))
            }
            "projects.locations.queues.tasks.buffer" => self.buffer(sb, name, input),
            "projects.locations.queues.tasks.get" => {
                let t = self.tasks.get(sb, name).ok_or_else(|| not_found(name))?;
                let full = matches!(input.query("responseView"), Some("FULL" | "2"));
                Ok(view(&t, full))
            }
            "projects.locations.queues.tasks.list" => {
                if self.queue_record(sb, name).is_none() {
                    return Err(not_found(name));
                }
                let full = matches!(input.query("responseView"), Some("FULL" | "2"));
                let mut tasks: Vec<Value> = self
                    .tasks
                    .list(sb, &format!("{name}/tasks/"))
                    .into_iter()
                    .map(|(_, t)| view(&t, full))
                    .collect();
                tasks.sort_by(|a, b| a["scheduleTime"].as_str().cmp(&b["scheduleTime"].as_str()));
                Ok(if tasks.is_empty() {
                    json!({})
                } else {
                    json!({"tasks": tasks})
                })
            }
            "projects.locations.queues.tasks.delete" => {
                self.tasks.delete(sb, name).ok_or_else(|| not_found(name))?;
                Ok(json!({}))
            }
            "projects.locations.queues.tasks.run" => {
                let mut t = self.tasks.get(sb, name).ok_or_else(|| not_found(name))?;
                t["scheduleTime"] = json!(self.ts(self.host.clock.now()));
                self.tasks.put(sb, name, &t)?;
                self.dispatch_later(sb, name);
                Ok(view(&t, full(&input.body)))
            }
            _ => Err(CloudError::not_implemented("cloudtasks", op)),
        }
    }

    /// The request becomes a task for the queue's HTTP target. `name` ends in the task id, or
    /// in nothing for one chosen here.
    fn buffer(&self, sb: &SandboxId, name: &str, input: &OpInput) -> Result<Value, CloudError> {
        let (queue, id) = name.split_once("/task/").unwrap_or((name, ""));
        let record = self
            .queue_record(sb, queue)
            .ok_or_else(|| not_found(queue))?;
        let target = &record["httpTarget"];
        if !target.is_object() {
            return Err(invalid("BufferTask needs a queue with an HTTP target.")
                .with_code("FAILED_PRECONDITION"));
        }
        let uri = &target["uriOverride"];
        let host = uri["host"]
            .as_str()
            .filter(|h| !h.is_empty())
            .ok_or_else(|| invalid("The queue's HTTP target needs uriOverride.host."))?;
        let scheme = match uri["scheme"].as_str() {
            Some("HTTP") => "http",
            _ => "https",
        };
        let port = uri["port"]
            .as_str()
            .map(str::to_string)
            .or_else(|| uri["port"].as_u64().map(|p| p.to_string()))
            .map_or_else(String::new, |p| format!(":{p}"));
        let path = uri["pathOverride"]["path"].as_str().unwrap_or_default();
        let mut headers = serde_json::Map::new();
        if let Some((_, v)) = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.insert("Content-Type".into(), json!(v));
        }
        let mut task = json!({"httpRequest": {
            "url": format!("{scheme}://{host}{port}{path}"),
            "httpMethod": target["httpMethod"].as_str().unwrap_or("POST"),
            "headers": headers,
            "body": base64::engine::general_purpose::STANDARD.encode(&input.raw),
        }});
        if !id.is_empty() {
            task["name"] = json!(format!("{queue}/tasks/{id}"));
        }
        let task = self.create(sb, queue, &task)?;
        Ok(json!({"task": view(&task, true)}))
    }

    fn create(&self, sb: &SandboxId, queue: &str, task: &Value) -> Result<Value, CloudError> {
        let req = &task["httpRequest"];
        let url = req["url"].as_str().unwrap_or_default();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err(invalid(
                "HttpRequest.url must be an absolute http or https URL.",
            ));
        }
        let name = match task["name"].as_str().filter(|n| !n.is_empty()) {
            Some(n) if queue_of(n) != queue => {
                return Err(invalid(format!("Task name must be under {queue}.")))
            }
            Some(n) => n.to_string(),
            None => format!(
                "{queue}/tasks/{}",
                self.host.ids.uuid().as_u128() % 10_000_000_000_000_000_000
            ),
        };
        let now = self.host.clock.now();
        let mut t = task.clone();
        t["name"] = json!(name);
        t["createTime"] = json!(self.ts(now));
        if t["scheduleTime"].as_str().is_none() {
            t["scheduleTime"] = json!(self.ts(now));
        }
        t["httpRequest"]["httpMethod"] = match &req["httpMethod"] {
            Value::Null => json!("POST"),
            m => m.clone(),
        };
        t["dispatchCount"] = json!(0);
        t["responseCount"] = json!(0);
        if t["dispatchDeadline"].is_null() {
            t["dispatchDeadline"] = json!("600s");
        }
        if !self.tasks.insert_new(sb, &name, &t)? {
            return Err(
                CloudError::already_exists("Requested entity already exists")
                    .with_code("ALREADY_EXISTS"),
            );
        }
        self.dispatch_later(sb, &name);
        Ok(t)
    }

    /// Dispatches stored tasks that nothing is dispatching, as after a restored snapshot.
    pub(crate) fn resume(&self, sb: &SandboxId) {
        for (name, _) in self.tasks.list(sb, "") {
            self.dispatch_later(sb, &name);
        }
    }

    /// Removes every task in the queue (purge).
    pub(crate) fn purge(&self, sb: &SandboxId, queue: &str) {
        for (k, _) in self.tasks.list(sb, &format!("{queue}/tasks/")) {
            self.tasks.delete(sb, &k);
        }
    }

    /// Dispatches the task at its schedule time, retrying failures with the queue's backoff
    /// until it succeeds, runs out of attempts, or is deleted. A paused queue holds its tasks.
    fn dispatch_later(&self, sb: &SandboxId, name: &str) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let slot = format!("{sb:?}|{name}");
        let generation = {
            let Ok(mut running) = self.running.lock() else {
                return;
            };
            if !running.insert(slot.clone()) {
                return;
            }
            self.generation.load(Ordering::SeqCst)
        };
        let me = self.clone();
        let sb = sb.clone();
        let name = name.to_string();
        rt.spawn(async move {
            me.run(&sb, &name, generation).await;
            if let Ok(mut r) = me.running.lock() {
                if me.current(generation) {
                    r.remove(&slot);
                }
            }
        });
    }

    fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }

    /// Replaces the dispatchers of the previous state with those of the tasks in `sandboxes`.
    pub(crate) fn restart(&self, sandboxes: &[SandboxId]) {
        if let Ok(mut running) = self.running.lock() {
            self.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
        }
        for sb in sandboxes {
            self.resume(sb);
        }
    }

    async fn run(&self, sb: &SandboxId, name: &str, generation: u64) {
        let queue = queue_of(name).to_string();
        while self.current(generation) {
            let Some(t) = self.tasks.get(sb, name) else {
                return;
            };
            let Some(q) = self.queue_record(sb, &queue) else {
                return;
            };
            let now = self.host.clock.now();
            let due = t["scheduleTime"]
                .as_str()
                .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
                .unwrap_or(now);
            if due > now || q["state"].as_str() != Some("RUNNING") {
                let wait = (due - now).whole_milliseconds().clamp(20, 200) as u64;
                tokio::time::sleep(Duration::from_millis(wait)).await;
                continue;
            }
            let attempt = t["dispatchCount"].as_u64().unwrap_or(0);
            let req = &t["httpRequest"];
            let body = req["body"]
                .as_str()
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .unwrap_or_default();
            let mut headers: Vec<(String, String)> = req["headers"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.to_lowercase(), v.as_str().unwrap_or_default().to_string()))
                .collect();
            if !headers.iter().any(|(k, _)| k == "content-type") {
                headers.push(("content-type".into(), "application/octet-stream".into()));
            }
            let short = |s: &str| s.rsplit('/').next().unwrap_or(s).to_string();
            headers.extend([
                ("x-cloudtasks-queuename".into(), short(&queue)),
                ("x-cloudtasks-taskname".into(), short(name)),
                ("x-cloudtasks-taskretrycount".into(), attempt.to_string()),
                (
                    "x-cloudtasks-taskexecutioncount".into(),
                    t["responseCount"].as_u64().unwrap_or(0).to_string(),
                ),
                (
                    "x-cloudtasks-tasketa".into(),
                    format!("{}", due.unix_timestamp()),
                ),
            ]);
            let push = Push {
                method: req["httpMethod"].as_str().unwrap_or("POST").to_string(),
                url: req["url"].as_str().unwrap_or_default().to_string(),
                headers,
                body: String::from_utf8_lossy(&body).into_owned(),
            };
            let sent = self.host.clock.now();
            let d = self
                .pusher
                .deliver(
                    &push,
                    Retry {
                        retries: 0,
                        backoff: Duration::ZERO,
                    },
                )
                .await;
            if !self.current(generation) {
                return;
            }
            let _turn = crate::turn();
            // The task may have been deleted while it ran.
            let Some(mut t) = self.tasks.get(sb, name) else {
                return;
            };
            if d.delivered {
                self.tasks.delete(sb, name);
                return;
            }
            let attempt = attempt + 1;
            let mut last = json!({"scheduleTime": self.ts(due), "dispatchTime": self.ts(sent)});
            if let Some(s) = d.status {
                last["responseTime"] = json!(self.ts(d.finished));
                last["responseStatus"] =
                    json!({"code": status_code(s), "message": format!("HTTP status code {s}")});
                t["responseCount"] = json!(t["responseCount"].as_u64().unwrap_or(0) + 1);
            }
            if t["firstAttempt"].is_null() {
                t["firstAttempt"] =
                    json!({"scheduleTime": self.ts(due), "dispatchTime": self.ts(sent)});
            }
            t["lastAttempt"] = last;
            t["dispatchCount"] = json!(attempt);
            let retry = &q["retryConfig"];
            let max = retry["maxAttempts"].as_i64().unwrap_or(100);
            if max >= 0 && attempt as i64 >= max {
                self.tasks.delete(sb, name);
                return;
            }
            let min = seconds(&retry["minBackoff"]).unwrap_or(0.1);
            let cap = seconds(&retry["maxBackoff"]).unwrap_or(3600.0);
            let doublings = retry["maxDoublings"].as_u64().unwrap_or(16);
            let wait = (min * 2f64.powi(attempt.saturating_sub(1).min(doublings) as i32)).min(cap);
            let next = self.host.clock.now() + time::Duration::milliseconds((wait * 1000.0) as i64);
            t["scheduleTime"] = json!(self.ts(next));
            if self.tasks.put(sb, name, &t).is_err() {
                return;
            }
        }
    }
}

/// The gRPC code Cloud Tasks reports for an HTTP status.
fn status_code(s: u16) -> u32 {
    match s {
        400 => 3,
        401 => 16,
        403 => 7,
        404 => 5,
        409 => 10,
        429 => 8,
        500..=599 => 14,
        _ => 2,
    }
}
