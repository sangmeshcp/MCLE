//! The executions of one domain, and how events move them.
//!
//! Timeouts and timers are applied when the domain is next looked at, each with its own time
//! as the event's timestamp, so what is read is what a running scheduler would have written.

use crate::state::{
    Activity, Config, Decision, Domain, Execution, Parent, StartedDecision, Timer, Type,
};
use crate::util::{after, epoch, object, R};
use mcle_sdk::{Host, SandboxId, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// AWS terminates an execution whose history reaches this many events.
const MAX_EVENTS: usize = 25_000;
pub const MAX_OPEN: usize = 1_000;

#[derive(Clone)]
pub struct Stores {
    pub domains: Store<Domain>,
    pub types: Store<Type>,
    pub executions: Store<Execution>,
}

pub struct World {
    pub sandbox: SandboxId,
    /// `account/region/domain`.
    pub key: String,
    pub now: i64,
    pub host: Host,
    pub stores: Stores,
    pub executions: BTreeMap<String, Execution>,
    dirty: BTreeSet<String>,
}

#[derive(Clone)]
enum Due {
    Execution,
    DecisionStart,
    DecisionClose,
    ActivityStart(String),
    ActivityClose(String),
    ActivityHeartbeat(String),
    ActivityRun(String),
    Timer(String),
}

/// Appends an event and gives its id.
pub fn push(e: &mut Execution, now: i64, kind: &str, attributes: Value) -> i64 {
    let id = e.events.len() as i64 + 1;
    let mut chars = kind.chars();
    let first = chars.next().map(|c| c.to_ascii_lowercase());
    let member: String = first.into_iter().chain(chars).collect();
    e.events.push(json!({
        "eventId": id,
        "eventType": kind,
        "eventTimestamp": epoch(now),
        format!("{member}EventAttributes"): attributes,
    }));
    id
}

pub fn workflow_type(e: &Execution) -> Value {
    json!({ "name": e.type_name, "version": e.type_version })
}

pub fn execution_of(e: &Execution) -> Value {
    json!({ "workflowId": e.workflow_id, "runId": e.run_id })
}

/// What a new execution is made from.
pub struct NewExecution {
    pub workflow_id: String,
    pub type_name: String,
    pub type_version: String,
    pub config: Config,
    pub input: Option<String>,
    pub tags: Vec<String>,
    pub parent: Option<Parent>,
    pub continued_from: Option<String>,
}

impl World {
    pub fn load(host: &Host, stores: &Stores, sandbox: &SandboxId, key: String) -> Self {
        let now = (host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64;
        let executions = stores
            .executions
            .list(sandbox, &format!("{key}/"))
            .into_iter()
            .map(|(_, e)| (e.run_id.clone(), e))
            .collect();
        let mut world = World {
            sandbox: sandbox.clone(),
            key,
            now,
            host: host.clone(),
            stores: stores.clone(),
            executions,
            dirty: BTreeSet::new(),
        };
        world.settle();
        world.expire();
        world
    }

    fn store_key(&self, e: &Execution) -> String {
        format!("{}/{}/{}", self.key, e.workflow_id, e.run_id)
    }

    pub fn save(&mut self) -> R<()> {
        for run in std::mem::take(&mut self.dirty) {
            if let Some(e) = self.executions.get(&run) {
                self.stores
                    .executions
                    .put(&self.sandbox, &self.store_key(e), e)?;
            }
        }
        Ok(())
    }

    /// Removes closed executions past the domain's retention period.
    fn expire(&mut self) {
        let Some(domain) = self.stores.domains.get(&self.sandbox, &self.key) else {
            return;
        };
        // NONE keeps nothing past the close.
        let days = domain.retention.parse::<i64>().unwrap_or(0);
        let cutoff = self.now - days * 86_400_000;
        let old: Vec<String> = self
            .executions
            .values()
            .filter(|e| e.close_ms.is_some_and(|c| c <= cutoff))
            .map(|e| e.run_id.clone())
            .collect();
        for run in old {
            if let Some(e) = self.executions.remove(&run) {
                self.stores
                    .executions
                    .delete(&self.sandbox, &self.store_key(&e));
                self.dirty.remove(&run);
            }
        }
    }

    pub fn take(&mut self, run: &str) -> Option<Execution> {
        self.executions.remove(run)
    }

    pub fn put(&mut self, e: Execution) {
        self.dirty.insert(e.run_id.clone());
        self.executions.insert(e.run_id.clone(), e);
    }

    /// The run id of the open execution of `workflow_id`.
    pub fn open_run(&self, workflow_id: &str) -> Option<String> {
        self.executions
            .values()
            .find(|e| e.open() && e.workflow_id == workflow_id)
            .map(|e| e.run_id.clone())
    }

    pub fn find_type(&self, kind: &str, name: &str, version: &str) -> Option<Type> {
        self.stores.types.get(
            &self.sandbox,
            &format!("{}/{kind}/{name}/{version}", self.key),
        )
    }

    pub fn token(&self, run: &str) -> String {
        let domain = self.key.rsplit('/').next().unwrap_or_default();
        format!("{domain}/{run}/{}", self.host.ids.hex(32))
    }

    /// Schedules a decision task, unless one is already waiting to be taken.
    pub fn wake(&self, e: &mut Execution) {
        if !e.open() {
            return;
        }
        match &e.decision {
            None => self.schedule_decision(e, true),
            Some(d) if d.started.is_some() => e.need_decision = true,
            Some(_) => {}
        }
    }

    fn schedule_decision(&self, e: &mut Execution, allow_sticky: bool) {
        let sticky = e.sticky.clone().filter(|_| allow_sticky);
        let task_list = sticky
            .as_ref()
            .map_or_else(|| e.config.task_list.clone(), |s| s.0.clone());
        let schedule_to_start = sticky.and_then(|s| s.1);
        let attributes = object([
            ("taskList", json!({ "name": task_list })),
            ("taskPriority", json!(e.config.task_priority)),
            ("startToCloseTimeout", json!(e.config.task_timeout)),
            ("scheduleToStartTimeout", json!(schedule_to_start)),
        ]);
        let scheduled_id = push(e, self.now, "DecisionTaskScheduled", attributes);
        e.need_decision = false;
        e.decision = Some(Decision {
            scheduled_id,
            scheduled_ms: self.now,
            task_list,
            schedule_deadline: after(self.now, schedule_to_start.as_deref()),
            started: None,
        });
    }

    /// Writes the first events of a new execution and adds it. `prepare` may append to the
    /// history before the first decision task is scheduled.
    pub fn begin(&mut self, new: NewExecution) -> String {
        let run_id = self.host.ids.alnum(22) + "=";
        let mut e = Execution {
            workflow_id: new.workflow_id,
            run_id: run_id.clone(),
            type_name: new.type_name,
            type_version: new.type_version,
            deadline: after(self.now, Some(&new.config.execution_timeout)),
            config: new.config,
            input: new.input,
            tags: new.tags,
            parent: new.parent,
            start_ms: self.now,
            close_ms: None,
            close_status: None,
            cancel_requested: false,
            events: Vec::new(),
            decision: None,
            need_decision: false,
            previous_started: 0,
            sticky: None,
            context: None,
            latest_activity_ms: None,
            activities: BTreeMap::new(),
            timers: BTreeMap::new(),
            children: BTreeMap::new(),
        };
        let parent = e
            .parent
            .as_ref()
            .map(|p| json!({ "workflowId": p.workflow_id, "runId": p.run_id }));
        let attributes = object([
            ("input", json!(e.input)),
            (
                "executionStartToCloseTimeout",
                json!(e.config.execution_timeout),
            ),
            ("taskStartToCloseTimeout", json!(e.config.task_timeout)),
            ("childPolicy", json!(e.config.child_policy)),
            ("taskList", json!({ "name": e.config.task_list })),
            ("taskPriority", json!(e.config.task_priority)),
            ("workflowType", workflow_type(&e)),
            ("tagList", json!(e.tags)),
            ("continuedExecutionRunId", json!(new.continued_from)),
            ("parentWorkflowExecution", json!(parent)),
            (
                "parentInitiatedEventId",
                json!(e.parent.as_ref().map(|p| p.initiated_id)),
            ),
            ("lambdaRole", json!(e.config.lambda_role)),
        ]);
        push(&mut e, self.now, "WorkflowExecutionStarted", attributes);
        self.schedule_decision(&mut e, false);
        self.put(e);
        run_id
    }

    /// Closes `e`, whose closing event is already written: tells its parent and, when `policy`
    /// is given, applies it to its open children.
    pub fn close(&mut self, e: &mut Execution, status: &str, policy: Option<&str>) {
        e.close_status = Some(status.to_string());
        e.close_ms = Some(self.now);
        e.decision = None;
        e.need_decision = false;
        e.activities.clear();
        e.timers.clear();
        let children = std::mem::take(&mut e.children);
        for child in children.values() {
            let Some(policy) = policy else { break };
            let Some(mut c) = self.take(&child.run_id) else {
                continue;
            };
            match policy {
                "TERMINATE" if c.open() => {
                    let own = c.config.child_policy.clone();
                    let attributes = object([
                        ("childPolicy", json!(own)),
                        ("cause", json!("CHILD_POLICY_APPLIED")),
                    ]);
                    push(&mut c, self.now, "WorkflowExecutionTerminated", attributes);
                    self.close(&mut c, "TERMINATED", Some(&own));
                }
                "REQUEST_CANCEL" if c.open() => {
                    c.cancel_requested = true;
                    push(
                        &mut c,
                        self.now,
                        "WorkflowExecutionCancelRequested",
                        json!({ "cause": "CHILD_POLICY_APPLIED" }),
                    );
                    self.wake(&mut c);
                }
                _ => {}
            }
            self.put(c);
        }
        self.tell_parent(e, status);
    }

    fn tell_parent(&mut self, e: &Execution, status: &str) {
        let Some(link) = e.parent.clone() else { return };
        if status == "CONTINUED_AS_NEW" {
            return;
        }
        let Some(mut p) = self.take(&link.run_id) else {
            return;
        };
        if p.open() && p.children.remove(&link.initiated_id).is_some() {
            let (kind, extra): (&str, &[&str]) = match status {
                "COMPLETED" => ("ChildWorkflowExecutionCompleted", &["result"]),
                "FAILED" => ("ChildWorkflowExecutionFailed", &["reason", "details"]),
                "CANCELED" => ("ChildWorkflowExecutionCanceled", &["details"]),
                "TIMED_OUT" => ("ChildWorkflowExecutionTimedOut", &["timeoutType"]),
                _ => ("ChildWorkflowExecutionTerminated", &[]),
            };
            let mut attributes = json!({
                "workflowExecution": execution_of(e),
                "workflowType": workflow_type(e),
                "initiatedEventId": link.initiated_id,
                "startedEventId": link.started_id,
            });
            // The closing event is the last one of the child's history.
            let closing = e.events.last().and_then(|v| {
                v.as_object()?
                    .iter()
                    .find(|(k, _)| k.ends_with("EventAttributes"))
                    .map(|(_, v)| v.clone())
            });
            for member in extra {
                if let Some(v) = closing.as_ref().and_then(|c| c.get(*member)) {
                    attributes[*member] = v.clone();
                }
            }
            push(&mut p, self.now, kind, attributes);
            self.wake(&mut p);
        }
        self.put(p);
    }

    pub fn terminate(
        &mut self,
        e: &mut Execution,
        cause: &str,
        reason: Option<&str>,
        details: Option<&str>,
        policy: &str,
    ) {
        let attributes = object([
            ("reason", json!(reason)),
            ("details", json!(details)),
            ("childPolicy", json!(policy)),
            ("cause", json!(cause)),
        ]);
        push(e, self.now, "WorkflowExecutionTerminated", attributes);
        self.close(e, "TERMINATED", Some(policy));
    }

    pub fn check_history(&mut self, e: &mut Execution) {
        if e.open() && e.events.len() >= MAX_EVENTS {
            let policy = e.config.child_policy.clone();
            self.terminate(e, "EVENT_LIMIT_EXCEEDED", None, None, &policy);
        }
    }

    fn next_due(e: &Execution) -> Option<(i64, Due)> {
        let mut due: Vec<(i64, Due)> = Vec::new();
        if let Some(t) = e.deadline {
            due.push((t, Due::Execution));
        }
        if let Some(d) = &e.decision {
            match &d.started {
                None => due.extend(d.schedule_deadline.map(|t| (t, Due::DecisionStart))),
                Some(s) => due.extend(s.deadline.map(|t| (t, Due::DecisionClose))),
            }
        }
        for (id, a) in &e.activities {
            let id = id.clone();
            due.extend(
                a.schedule_to_close_deadline
                    .map(|t| (t, Due::ActivityClose(id.clone()))),
            );
            match &a.started {
                None => due.extend(
                    a.schedule_to_start_deadline
                        .map(|t| (t, Due::ActivityStart(id.clone()))),
                ),
                Some(s) => {
                    due.extend(s.close_deadline.map(|t| (t, Due::ActivityRun(id.clone()))));
                    due.extend(
                        s.heartbeat_deadline
                            .map(|t| (t, Due::ActivityHeartbeat(id.clone()))),
                    );
                }
            }
        }
        for (id, Timer { fire_ms, .. }) in &e.timers {
            due.push((*fire_ms, Due::Timer(id.clone())));
        }
        due.into_iter().min_by_key(|(t, _)| *t)
    }

    /// Applies every timer and timeout that has come due, in the order of their times.
    fn settle(&mut self) {
        let now = self.now;
        loop {
            let first = self
                .executions
                .values()
                .filter(|e| e.open())
                .filter_map(|e| Self::next_due(e).map(|(t, d)| (t, e.run_id.clone(), d)))
                .filter(|(t, ..)| *t <= now)
                .min_by_key(|(t, ..)| *t);
            let Some((at, run, due)) = first else { break };
            let Some(mut e) = self.take(&run) else { break };
            self.now = at;
            self.apply(&mut e, due);
            self.check_history(&mut e);
            self.put(e);
        }
        self.now = now;
    }

    fn activity_timed_out(&self, e: &mut Execution, id: &str, kind: &str) {
        let Some(a) = e.activities.remove(id) else {
            return;
        };
        let attributes = object([
            ("timeoutType", json!(kind)),
            ("scheduledEventId", json!(a.scheduled_id)),
            (
                "startedEventId",
                json!(a.started.as_ref().map_or(0, |s| s.event_id)),
            ),
            ("details", json!(a.details)),
        ]);
        push(e, self.now, "ActivityTaskTimedOut", attributes);
        self.wake(e);
    }

    fn apply(&mut self, e: &mut Execution, due: Due) {
        match due {
            Due::Execution => {
                let policy = e.config.child_policy.clone();
                push(
                    e,
                    self.now,
                    "WorkflowExecutionTimedOut",
                    json!({ "timeoutType": "START_TO_CLOSE", "childPolicy": policy }),
                );
                self.close(e, "TIMED_OUT", Some(&policy));
            }
            Due::DecisionStart => {
                let Some(d) = e.decision.take() else { return };
                push(
                    e,
                    self.now,
                    "DecisionTaskTimedOut",
                    json!({ "timeoutType": "SCHEDULE_TO_START",
                            "scheduledEventId": d.scheduled_id, "startedEventId": 0 }),
                );
                e.sticky = None;
                self.schedule_decision(e, false);
            }
            Due::DecisionClose => {
                let Some(d) = e.decision.take() else { return };
                push(
                    e,
                    self.now,
                    "DecisionTaskTimedOut",
                    json!({ "timeoutType": "START_TO_CLOSE",
                            "scheduledEventId": d.scheduled_id,
                            "startedEventId": d.started.map_or(0, |s| s.event_id) }),
                );
                e.sticky = None;
                self.schedule_decision(e, false);
            }
            Due::ActivityStart(id) => self.activity_timed_out(e, &id, "SCHEDULE_TO_START"),
            Due::ActivityClose(id) => self.activity_timed_out(e, &id, "SCHEDULE_TO_CLOSE"),
            Due::ActivityRun(id) => self.activity_timed_out(e, &id, "START_TO_CLOSE"),
            Due::ActivityHeartbeat(id) => self.activity_timed_out(e, &id, "HEARTBEAT"),
            Due::Timer(id) => {
                let Some(t) = e.timers.remove(&id) else {
                    return;
                };
                push(
                    e,
                    self.now,
                    "TimerFired",
                    json!({ "timerId": id, "startedEventId": t.started_id }),
                );
                self.wake(e);
            }
        }
    }

    /// Takes the waiting task of highest priority, then longest wait, from a task list.
    pub fn take_decision_task(
        &mut self,
        task_list: &str,
        identity: Option<&str>,
    ) -> Option<String> {
        let run = self
            .executions
            .values()
            .filter(|e| e.open())
            .filter_map(|e| {
                let d = e.decision.as_ref()?;
                (d.started.is_none() && d.task_list == task_list).then(|| {
                    (
                        priority(e.config.task_priority.as_deref()),
                        d.scheduled_ms,
                        e,
                    )
                })
            })
            .min_by_key(|(p, at, e)| (std::cmp::Reverse(*p), *at, e.run_id.clone()))
            .map(|(.., e)| e.run_id.clone())?;
        let mut e = self.take(&run)?;
        let token = self.token(&run);
        let mut d = e.decision.take()?;
        let attributes = object([
            ("identity", json!(identity)),
            ("scheduledEventId", json!(d.scheduled_id)),
        ]);
        let event_id = push(&mut e, self.now, "DecisionTaskStarted", attributes);
        d.started = Some(StartedDecision {
            event_id,
            deadline: after(self.now, Some(&e.config.task_timeout)),
            token,
        });
        e.decision = Some(d);
        self.put(e);
        Some(run)
    }

    pub fn take_activity_task(
        &mut self,
        task_list: &str,
        identity: Option<&str>,
    ) -> Option<(String, String)> {
        let (run, id) = self
            .executions
            .values()
            .filter(|e| e.open())
            .flat_map(|e| e.activities.iter().map(move |(id, a)| (e, id, a)))
            .filter(|(.., a)| a.started.is_none() && a.task_list == task_list)
            .min_by_key(|(e, _, a)| {
                (
                    std::cmp::Reverse(priority(a.priority.as_deref())),
                    a.scheduled_ms,
                    e.run_id.clone(),
                    a.scheduled_id,
                )
            })
            .map(|(e, id, _)| (e.run_id.clone(), id.clone()))?;
        let mut e = self.take(&run)?;
        let token = self.token(&run);
        let mut a: Activity = e.activities.remove(&id)?;
        let attributes = object([
            ("identity", json!(identity)),
            ("scheduledEventId", json!(a.scheduled_id)),
        ]);
        let event_id = push(&mut e, self.now, "ActivityTaskStarted", attributes);
        a.started = Some(crate::state::StartedActivity {
            event_id,
            token,
            close_deadline: after(self.now, a.start_to_close.as_deref()),
            heartbeat_deadline: after(self.now, a.heartbeat.as_deref()),
        });
        e.activities.insert(id.clone(), a);
        self.put(e);
        Some((run, id))
    }
}

pub fn priority(p: Option<&str>) -> i32 {
    p.and_then(|p| p.parse().ok()).unwrap_or(0)
}
