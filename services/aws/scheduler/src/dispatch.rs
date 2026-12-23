//! Fires due schedules and delivers to their targets. A due occurrence is stored as a pending
//! delivery before the schedule moves on, so delivery is at least once across a restore.

use crate::{at_millis, millis, target, Schedule, Scheduler};
use mcle_cloud_aws::targets::{self, As, Call};
use mcle_engine_schedule::{parse, Expression};
use mcle_sdk::SandboxId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

/// Real time between looks at the clock while schedules are waiting.
const TICK: Duration = Duration::from_millis(100);
/// Occurrences one look makes up for after the clock jumps; the rest are skipped.
const CATCH_UP: usize = 100;
const MAX_PENDING: usize = 10_000;
/// Deliveries on the wire at once.
const MAX_IN_FLIGHT: usize = 16;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Pending {
    schedule: String,
    version: u64,
    scheduled_ms: i64,
    due_ms: i64,
    attempts: u64,
    execution: String,
}

#[derive(Default)]
pub(crate) struct Dispatcher {
    running: Mutex<HashSet<String>>,
    in_flight: Mutex<HashSet<(String, String)>>,
    /// Raised when state is replaced; work started before then stops.
    generation: AtomicU64,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Scheduler {
    fn has_work(&self, sb: &SandboxId) -> bool {
        !self.pending.list(sb, "").is_empty()
            || self
                .schedules
                .list(sb, "")
                .iter()
                .any(|(_, s)| s.state == "ENABLED" && s.next_ms.is_some())
    }

    /// Looks after `sb` while it has schedules to fire or deliveries to make.
    pub(crate) fn watch(self: &Arc<Self>, sb: &SandboxId) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut running = held(&self.dispatcher.running);
        if running.contains(&sb.0) || !self.has_work(sb) {
            return;
        }
        running.insert(sb.0.clone());
        let generation = self.dispatcher.generation.load(Ordering::SeqCst);
        rt.spawn(run(Arc::downgrade(self), sb.clone(), generation));
    }

    pub(crate) fn restart(self: &Arc<Self>, sandboxes: &[SandboxId]) {
        {
            let mut running = held(&self.dispatcher.running);
            self.dispatcher.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
            held(&self.dispatcher.in_flight).clear();
        }
        for sb in sandboxes {
            self.watch(sb);
        }
    }

    fn current(&self, generation: u64) -> bool {
        self.dispatcher.generation.load(Ordering::SeqCst) == generation
    }

    /// Turns every due occurrence into a pending delivery.
    fn fire(&self, sb: &SandboxId, now: i64) {
        let _guard = self.lock();
        let mut waiting = self.pending.list(sb, "").len();
        for (key, mut s) in self.schedules.list(sb, "") {
            if s.state != "ENABLED" || s.next_ms.is_none_or(|n| n > now) {
                continue;
            }
            let Ok(expression) = parse(&s.expression) else {
                continue;
            };
            let start = s.start_ms.unwrap_or(s.created_ms);
            let after = |ms: i64| {
                let next = match expression {
                    Expression::At(_) => None,
                    _ => expression.next(at_millis(ms), at_millis(start)).map(millis),
                };
                next.filter(|n| s.end_ms.is_none_or(|e| *n <= e))
            };
            let mut next = s.next_ms;
            for _ in 0..CATCH_UP {
                let Some(due) = next.filter(|n| *n <= now) else {
                    break;
                };
                if waiting >= MAX_PENDING {
                    break;
                }
                waiting += 1;
                let execution = self.host.ids.uuid().to_string();
                let pending = Pending {
                    schedule: key.clone(),
                    version: s.version,
                    scheduled_ms: due,
                    due_ms: due,
                    attempts: 0,
                    execution: execution.clone(),
                };
                let _ = self.pending.put(sb, &execution, &pending);
                next = after(due);
            }
            if next.is_some_and(|n| n <= now) {
                next = after(now);
            }
            s.next_ms = next;
            let _ = self.schedules.put(sb, &key, &s);
        }
    }

    /// The pending deliveries to start now, marked as in flight.
    fn due(&self, sb: &SandboxId, now: i64) -> Vec<Pending> {
        let mut in_flight = held(&self.dispatcher.in_flight);
        let mut waiting: Vec<Pending> = self
            .pending
            .list(sb, "")
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| {
                p.due_ms <= now && !in_flight.contains(&(sb.0.clone(), p.execution.clone()))
            })
            .collect();
        waiting.sort_by_key(|p| p.due_ms);
        waiting.truncate(MAX_IN_FLIGHT.saturating_sub(in_flight.len()));
        for p in &waiting {
            in_flight.insert((sb.0.clone(), p.execution.clone()));
        }
        waiting
    }

    /// Runs `call` as the schedule's role.
    async fn send(
        &self,
        sb: &SandboxId,
        s: &Schedule,
        arn: &str,
        call: Call,
    ) -> Result<(), (String, String)> {
        let role = s.target["RoleArn"].as_str().unwrap_or_default();
        let who = As {
            sandbox: sb,
            principal: targets::role_principal(role, "scheduler", &s.name, &s.arn),
            origin: targets::resource_id(&s.arn),
            depth: 1,
        };
        // A universal target has no ARN of its own: it runs where the schedule is.
        let arn = match arn.starts_with("arn:aws:scheduler:::") {
            true => &s.arn,
            false => arn,
        };
        match targets::invoke(&self.host, who, arn, call).await {
            Err(e) => Err(targets::error_text(&e)),
            Ok(out) => match targets::undelivered(&out) {
                Some(why) => Err(("TargetError".into(), why)),
                None => Ok(()),
            },
        }
    }

    /// The target's Input with the context attributes filled in.
    fn input(&self, s: &Schedule, p: &Pending) -> Option<String> {
        let time = at_millis(p.scheduled_ms)
            .format(&Rfc3339)
            .unwrap_or_default();
        s.target["Input"].as_str().map(|text| {
            text.replace("<aws.scheduler.schedule-arn>", &s.arn)
                .replace("<aws.scheduler.scheduled-time>", &time)
                .replace("<aws.scheduler.execution-id>", &p.execution)
                .replace(
                    "<aws.scheduler.attempt-number>",
                    &(p.attempts + 1).to_string(),
                )
        })
    }

    async fn dead_letter(
        &self,
        sb: &SandboxId,
        s: &Schedule,
        input: Option<String>,
        code: &str,
        message: &str,
    ) {
        let Some(queue) = s.target["DeadLetterConfig"]["Arn"].as_str() else {
            return;
        };
        let base = self.host.config().public_base_url;
        let body = input.unwrap_or_else(|| "{}".into());
        let Ok(mut call) =
            targets::target_call(&base, queue, &body, &targets::TargetParams::default())
        else {
            return;
        };
        let attribute = |v: &str| json!({"DataType": "String", "StringValue": v});
        let code = if code.is_empty() { "TargetError" } else { code };
        call.body["MessageAttributes"] = json!({
            "ERROR_CODE": attribute(code),
            "ERROR_MESSAGE": attribute(message),
            "SCHEDULE_ARN": attribute(&s.arn),
            "TARGET_ARN": attribute(s.target["Arn"].as_str().unwrap_or_default()),
        });
        // Nothing more can be done for a queue that refuses it.
        let _ = self.send(sb, s, queue, call).await;
    }

    async fn deliver(&self, sb: SandboxId, mut p: Pending, generation: u64) {
        let schedule = self
            .schedules
            .get(&sb, &p.schedule)
            .filter(|s| s.version == p.version);
        let Some(s) = schedule else {
            self.finish(&sb, &p);
            return;
        };
        let input = self.input(&s, &p);
        let arn = s.target["Arn"].as_str().unwrap_or_default();
        let base = self.host.config().public_base_url;
        let result = match target::call(&base, &s.target, input.clone()) {
            Ok(call) => self.send(&sb, &s, arn, call).await,
            Err(why) => Err(("TargetError".into(), why)),
        };
        // The delivery belongs to state that has since been replaced.
        if !self.current(generation) {
            return;
        }
        if let Err((code, message)) = result {
            let retry = &s.target["RetryPolicy"];
            let limit = retry["MaximumRetryAttempts"].as_u64().unwrap_or(185);
            let age = retry["MaximumEventAgeInSeconds"].as_i64().unwrap_or(86400);
            p.attempts += 1;
            let now = millis(self.host.clock.now());
            let due = now + (1000i64 << p.attempts.min(9)).min(300_000);
            if p.attempts <= limit && due - p.scheduled_ms <= age * 1000 {
                p.due_ms = due;
                let _guard = self.lock();
                let _ = self.pending.put(&sb, &p.execution, &p);
                held(&self.dispatcher.in_flight).remove(&(sb.0.clone(), p.execution.clone()));
                return;
            }
            self.dead_letter(&sb, &s, input, &code, &message).await;
            if !self.current(generation) {
                return;
            }
        }
        self.finish(&sb, &p);
    }

    /// Drops a delivery, and a schedule that asked to be deleted once it has nothing left.
    fn finish(&self, sb: &SandboxId, p: &Pending) {
        let _guard = self.lock();
        self.pending.delete(sb, &p.execution);
        held(&self.dispatcher.in_flight).remove(&(sb.0.clone(), p.execution.clone()));
        let done = self.schedules.get(sb, &p.schedule).is_some_and(|s| {
            s.after_completion == "DELETE" && s.next_ms.is_none() && s.version == p.version
        });
        let others = self
            .pending
            .list(sb, "")
            .iter()
            .any(|(_, o)| o.schedule == p.schedule);
        if done && !others {
            self.schedules.delete(sb, &p.schedule);
        }
    }
}

async fn run(me: Weak<Scheduler>, sb: SandboxId, generation: u64) {
    loop {
        {
            let Some(s) = me.upgrade() else { return };
            if !s.current(generation) {
                return;
            }
            let now = millis(s.host.clock.now());
            s.fire(&sb, now);
            for pending in s.due(&sb, now) {
                let (me, sb) = (s.clone(), sb.clone());
                tokio::spawn(async move { me.deliver(sb, pending, generation).await });
            }
            let mut running = held(&s.dispatcher.running);
            if !s.current(generation) {
                return;
            }
            if !s.has_work(&sb) {
                running.remove(&sb.0);
                return;
            }
        }
        tokio::time::sleep(TICK).await;
    }
}
