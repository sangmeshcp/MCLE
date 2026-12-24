//! The loop that polls running pipes, and what happens to a batch: filter, enrich, deliver, and
//! on failure retry or dead-letter.

use crate::source::{Item, Position, Source};
use crate::{spec, template, Pipe, Pipes};
use mcle_cloud_aws::targets::{self, Call, TargetParams};
use mcle_engine_pubsub::filter;
use mcle_sdk::SandboxId;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// Real time between looks at the sources.
const TICK: Duration = Duration::from_millis(100);
/// Batches on the wire at once; a pipe has one at most.
const MAX_IN_FLIGHT: usize = 16;

#[derive(Default)]
pub(crate) struct Runner {
    running: Mutex<HashSet<String>>,
    busy: Mutex<HashSet<(String, String)>>,
    /// Raised when state is replaced; work started before then stops.
    generation: AtomicU64,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// Why a batch was not delivered, per event index; `None` means all of it was.
struct Outcome {
    failed: HashSet<usize>,
    error: Option<String>,
}

impl Outcome {
    fn all(n: usize, error: String) -> Self {
        Outcome {
            failed: (0..n).collect(),
            error: Some(error),
        }
    }
}

/// A record as filters and templates see it: a stream record's data decoded.
fn readable(source: Source, record: &Value) -> Value {
    let mut r = record.clone();
    if source == Source::Kinesis {
        r["data"] = Pipes::decode(r["data"].as_str().unwrap_or_default());
    }
    r
}

/// Whether any filter accepts the record. Text that holds JSON is matched as JSON.
fn accepted(patterns: &[Value], source: Source, record: &Value) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let mut r = readable(source, record);
    for member in ["body", "data"] {
        if let Some(parsed) = r[member]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        {
            r[member] = parsed;
        }
    }
    patterns.iter().any(|p| filter::matches(p, &r))
}

impl Pipes {
    fn any_running(&self, sb: &SandboxId) -> bool {
        self.pipes
            .list(sb, "")
            .iter()
            .any(|(_, p)| p.desired == "RUNNING")
    }

    /// Looks after `sb` while it has running pipes.
    pub(crate) fn watch(self: &Arc<Self>, sb: &SandboxId) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut running = held(&self.runner.running);
        if running.contains(&sb.0) || !self.any_running(sb) {
            return;
        }
        running.insert(sb.0.clone());
        let generation = self.runner.generation.load(Ordering::SeqCst);
        rt.spawn(poll(Arc::downgrade(self), sb.clone(), generation));
    }

    pub(crate) fn restart(self: &Arc<Self>, sandboxes: &[SandboxId]) {
        {
            let mut running = held(&self.runner.running);
            self.runner.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
            held(&self.runner.busy).clear();
        }
        for sb in sandboxes {
            self.watch(sb);
        }
    }

    fn current(&self, generation: u64) -> bool {
        self.runner.generation.load(Ordering::SeqCst) == generation
    }

    /// The pipes with a batch to read now, marked busy.
    fn ready(&self, sb: &SandboxId) -> Vec<(String, Pipe, Source, Option<u64>)> {
        let now = self.now_ms();
        let mut out = Vec::new();
        for (key, pipe) in self.pipes.list(sb, "") {
            let slot = (sb.0.clone(), key.clone());
            if pipe.desired != "RUNNING" || held(&self.runner.busy).contains(&slot) {
                continue;
            }
            if held(&self.runner.busy).len() >= MAX_IN_FLIGHT {
                break;
            }
            let Some(source) = spec::source_of(&pipe.source) else {
                continue;
            };
            let mut position = self.positions.get(sb, &key).unwrap_or_default();
            if position.retry_at_ms > now {
                continue;
            }
            let Some((watermark, available)) = self.waiting(sb, source, &pipe, &position) else {
                continue;
            };
            let own = &pipe.source_parameters[spec::source_member(source)];
            let window = own["MaximumBatchingWindowInSeconds"].as_i64().unwrap_or(0) * 1000;
            let size = own["BatchSize"].as_u64().unwrap_or(10) as usize;
            if window > 0 && (source != Source::Queue || available < size) {
                match position.waiting_since_ms {
                    Some(since) if now - since >= window => {}
                    Some(_) => continue,
                    None => {
                        position.waiting_since_ms = Some(now);
                        let _ = self.positions.put(sb, &key, &position);
                        continue;
                    }
                }
            }
            held(&self.runner.busy).insert(slot);
            out.push((key, pipe, source, watermark));
        }
        out
    }

    /// Changes a pipe's position, unless the pipe was deleted or updated meanwhile.
    fn moved(&self, sb: &SandboxId, key: &str, pipe: &Pipe, f: impl FnOnce(&mut Position)) {
        let _guard = self.lock();
        if self
            .pipes
            .get(sb, key)
            .is_none_or(|p| p.version != pipe.version || p.created_ms != pipe.created_ms)
        {
            return;
        }
        let mut position = self.positions.get(sb, key).unwrap_or_default();
        f(&mut position);
        let _ = self.positions.put(sb, key, &position);
    }

    /// Records why a pipe is not making progress, for `DescribePipe`.
    fn report(&self, sb: &SandboxId, key: &str, pipe: &Pipe, reason: Option<String>) {
        let _guard = self.lock();
        let Some(mut p) = self
            .pipes
            .get(sb, key)
            .filter(|p| p.version == pipe.version)
        else {
            return;
        };
        if p.state_reason != reason {
            p.state_reason = reason;
            let _ = self.pipes.put(sb, key, &p);
        }
    }

    fn backoff(&self, position: &mut Position) {
        let now = self.now_ms();
        position.failures = position.failures.saturating_add(1);
        position.retry_at_ms = now + (500i64 << position.failures.min(7)).min(60_000);
    }

    fn reserved(&self, pipe: &Pipe, event: &Value) -> Vec<(&'static str, Value)> {
        vec![
            ("aws.pipes.pipe-arn", json!(pipe.arn)),
            ("aws.pipes.pipe-name", json!(pipe.name)),
            ("aws.pipes.target-arn", json!(pipe.target)),
            (
                "aws.pipes.event.ingestion-time",
                json!(self.host.clock.now().unix_timestamp()),
            ),
            ("aws.pipes.event", event.clone()),
            ("aws.pipes.event.json", event.clone()),
        ]
    }

    /// The event through an input template, as text.
    fn shaped(&self, pipe: &Pipe, parameters: &Value, event: &Value) -> Result<String, String> {
        match parameters["InputTemplate"].as_str() {
            Some(t) => template::fill(t, event, &self.reserved(pipe, event)),
            None => Ok(event.to_string()),
        }
    }

    /// The events as one JSON array, each through `parameters`' template.
    fn array(&self, pipe: &Pipe, parameters: &Value, events: &[Value]) -> Result<Value, String> {
        events
            .iter()
            .map(|e| {
                let text = self.shaped(pipe, parameters, e)?;
                Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
            })
            .collect::<Result<Vec<_>, String>>()
            .map(Value::Array)
    }

    /// Calls a function or an express state machine with `input`, waiting for its answer.
    async fn ask(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        arn: &str,
        input: &Value,
    ) -> Result<Value, String> {
        let params = TargetParams {
            synchronous: true,
            http: pipe.enrichment_parameters["HttpParameters"].clone(),
            ..Default::default()
        };
        let base = self.host.config().public_base_url;
        let call = targets::target_call(&base, arn, &input.to_string(), &params)?;
        let out = self
            .send(sb, pipe, arn, call)
            .await
            .map_err(|e| targets::error_text(&e).1)?;
        if let Some(why) = targets::undelivered(&out) {
            return Err(why);
        }
        if targets::target_kind(arn) == Some("apidestination") {
            return Ok(targets::response_json(&out)["Body"].clone());
        }
        if targets::target_kind(arn) != Some("states") {
            let bytes = targets::response_bytes(&out);
            return Ok(
                serde_json::from_slice(&bytes).unwrap_or_else(|_| match bytes.is_empty() {
                    true => Value::Null,
                    false => Value::String(String::from_utf8_lossy(&bytes).into_owned()),
                }),
            );
        }
        let described = targets::response_json(&out);
        if described["status"] != "SUCCEEDED" {
            return Err(format!(
                "the state machine ended {}: {}",
                described["status"].as_str().unwrap_or("abnormally"),
                described["error"].as_str().unwrap_or_default()
            ));
        }
        Ok(described["output"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null))
    }

    fn target_call(&self, pipe: &Pipe, event: &Value, text: &str) -> Result<Call, String> {
        let parameters = &pipe.target_parameters;
        let dynamic = |v: &Value| {
            v.as_str().and_then(|s| match s.starts_with("$.") {
                true => template::path(event, s).map(|v| match v {
                    Value::String(s) => s,
                    v => v.to_string(),
                }),
                false => Some(s.to_string()),
            })
        };
        if spec::kind_of(&pipe.target) == Some("logs") {
            let group = pipe
                .target
                .split_once(":log-group:")
                .map(|(_, g)| g.trim_end_matches(":*"))
                .unwrap_or_default();
            let now = self.now_ms();
            return Ok(Call::new(
                "logs",
                "PutLogEvents",
                json!({
                    "logGroupName": group,
                    "logStreamName": parameters["CloudWatchLogsParameters"]["LogStreamName"],
                    "logEvents": [{"timestamp": now, "message": text}],
                }),
            ));
        }
        let queue = &parameters["SqsQueueParameters"];
        let bus = &parameters["EventBridgeEventBusParameters"];
        let kind = |m: &str| parameters[m]["InvocationType"] == "FIRE_AND_FORGET";
        let source_service = pipe.source.split(':').nth(2).unwrap_or_default();
        let params = TargetParams {
            message_group_id: dynamic(&queue["MessageGroupId"]),
            message_dedup_id: dynamic(&queue["MessageDeduplicationId"]),
            partition_key: dynamic(&parameters["KinesisStreamParameters"]["PartitionKey"]),
            detail_type: dynamic(&bus["DetailType"])
                .or_else(|| Some(format!("Event from aws:{source_service}"))),
            event_source: dynamic(&bus["Source"]).or_else(|| Some(format!("Pipe {}", pipe.name))),
            resources: bus["Resources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(dynamic)
                .collect(),
            asynchronous: kind("LambdaFunctionParameters"),
            synchronous: false,
            http: parameters["HttpParameters"].clone(),
        };
        let base = self.host.config().public_base_url;
        targets::target_call(&base, &pipe.target, text, &params)
    }

    async fn deliver(
        &self,
        sb: &SandboxId,
        pipe: &Pipe,
        events: &[Value],
        ids: &[String],
    ) -> Outcome {
        let n = events.len();
        let parameters = &pipe.target_parameters;
        let kind = spec::kind_of(&pipe.target);
        // Functions and state machines take the whole batch.
        if matches!(kind, Some("lambda" | "states")) {
            let input = match self.array(pipe, parameters, events) {
                Ok(v) => v,
                Err(why) => return Outcome::all(n, why),
            };
            let call = match self.target_call(pipe, &Value::Null, &input.to_string()) {
                Ok(c) => c,
                Err(why) => return Outcome::all(n, why),
            };
            let out = match self.send(sb, pipe, &pipe.target, call).await {
                Ok(out) => out,
                Err(e) => return Outcome::all(n, targets::error_text(&e).1),
            };
            if let Some(why) = targets::undelivered(&out) {
                return Outcome::all(n, why);
            }
            let failed: HashSet<usize> = targets::response_json(&out)["batchItemFailures"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["itemIdentifier"].as_str())
                .filter_map(|id| ids.iter().position(|i| i == id))
                .collect();
            let error = (!failed.is_empty()).then(|| "the target reported failed items".into());
            return Outcome { failed, error };
        }
        let mut outcome = Outcome {
            failed: HashSet::new(),
            error: None,
        };
        for (i, event) in events.iter().enumerate() {
            let sent = match self
                .shaped(pipe, parameters, event)
                .and_then(|text| self.target_call(pipe, event, &text))
            {
                Ok(call) => match self.send(sb, pipe, &pipe.target, call).await {
                    Ok(out) => targets::undelivered(&out).map_or(Ok(()), Err),
                    Err(e) => Err(targets::error_text(&e).1),
                },
                Err(why) => Err(why),
            };
            if let Err(why) = sent {
                outcome.failed.insert(i);
                outcome.error = Some(why);
            }
        }
        outcome
    }

    /// Enriches and delivers the events of a batch.
    async fn forward(
        &self,
        sb: &SandboxId,
        source: Source,
        pipe: &Pipe,
        items: &[&Item],
    ) -> Outcome {
        let events: Vec<Value> = items.iter().map(|i| readable(source, &i.record)).collect();
        // A function sees stream data as the source sends it.
        let raw: Vec<Value> = items.iter().map(|i| i.record.clone()).collect();
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let templated = |p: &Value| !p["InputTemplate"].is_null();
        let Some(enrichment) = &pipe.enrichment else {
            let events = match templated(&pipe.target_parameters) {
                true => &events,
                false => &raw,
            };
            return self.deliver(sb, pipe, events, &ids).await;
        };
        let parameters = &pipe.enrichment_parameters;
        let shown = match templated(parameters) {
            true => &events,
            false => &raw,
        };
        let answered = match self.array(pipe, parameters, shown) {
            Ok(input) => self.ask(sb, pipe, enrichment, &input).await,
            Err(why) => Err(why),
        };
        let enriched = match answered {
            Ok(Value::Null) => Vec::new(),
            Ok(Value::Array(a)) => a,
            Ok(v) => vec![v],
            Err(why) => return Outcome::all(items.len(), format!("enrichment failed: {why}")),
        };
        if enriched.is_empty() {
            return Outcome {
                failed: HashSet::new(),
                error: None,
            };
        }
        // What the enrichment returns is no longer tied to the records, so it succeeds or fails
        // as a whole.
        match self.deliver(sb, pipe, &enriched, &[]).await.error {
            Some(why) => Outcome::all(items.len(), why),
            None => Outcome {
                failed: HashSet::new(),
                error: None,
            },
        }
    }

    /// Sends what is known about records a stream pipe gives up on to its dead-letter target.
    async fn dead_letter(
        &self,
        sb: &SandboxId,
        source: Source,
        pipe: &Pipe,
        items: &[&Item],
        why: &str,
    ) {
        let own = &pipe.source_parameters[spec::source_member(source)];
        let Some(arn) = own["DeadLetterConfig"]["Arn"].as_str() else {
            return;
        };
        let (Some(first), Some(last)) = (items.first(), items.last()) else {
            return;
        };
        let info = match source {
            Source::Kinesis => "KinesisBatchInfo",
            _ => "DDBStreamBatchInfo",
        };
        let body = json!({
            "context": {"partnerResourceArn": pipe.arn, "condition": "RetryAttemptsExhausted",
                        "errorMessage": why},
            info: {"shardId": first.shard, "startSequenceNumber": first.id,
                   "endSequenceNumber": last.id, "batchSize": items.len(), "streamArn": pipe.source},
            "version": "1.0",
            "timestamp": self.host.clock.now().unix_timestamp(),
        });
        let base = self.host.config().public_base_url;
        if let Ok(call) =
            targets::target_call(&base, arn, &body.to_string(), &TargetParams::default())
        {
            // Nothing more can be done for a dead-letter target that refuses it.
            let _ = self.send(sb, pipe, arn, call).await;
        }
    }

    async fn batch(
        &self,
        sb: &SandboxId,
        key: &str,
        pipe: &Pipe,
        source: Source,
        watermark: Option<u64>,
    ) {
        let generation = self.runner.generation.load(Ordering::SeqCst);
        let position = self.positions.get(sb, key).unwrap_or_default();
        let items = match self.read(sb, source, pipe, &position).await {
            Ok(items) => items,
            Err(e) => {
                let why = targets::error_text(&e).1;
                self.report(sb, key, pipe, Some(why));
                self.moved(sb, key, pipe, |p| self.backoff(p));
                return;
            }
        };
        if items.is_empty() {
            self.moved(sb, key, pipe, |p| {
                p.drained = watermark;
                p.waiting_since_ms = None;
            });
            return;
        }
        let patterns = spec::patterns(&pipe.source_parameters).unwrap_or_default();
        let (matched, skipped): (Vec<&Item>, Vec<&Item>) = items
            .iter()
            .partition(|i| accepted(&patterns, source, &i.record));
        let outcome = match matched.is_empty() {
            true => Outcome {
                failed: HashSet::new(),
                error: None,
            },
            false => self.forward(sb, source, pipe, &matched).await,
        };
        // The receipts and positions belong to state that has since been replaced.
        if !self.current(generation) {
            return;
        }
        self.report(sb, key, pipe, outcome.error.clone());
        if source == Source::Queue {
            let receipts: Vec<&str> = matched
                .iter()
                .enumerate()
                .filter(|(i, _)| !outcome.failed.contains(i))
                .map(|(_, item)| *item)
                .chain(skipped)
                .filter_map(|i| i.receipt.as_deref())
                .collect();
            if let Err(e) = self.delete_messages(sb, pipe, &receipts).await {
                self.report(sb, key, pipe, Some(targets::error_text(&e).1));
            }
            // Failed messages come back after the queue's visibility timeout.
            self.moved(sb, key, pipe, |p| p.waiting_since_ms = None);
            return;
        }
        // Everything before the first failed record is done with.
        let first_failed = outcome
            .failed
            .iter()
            .filter_map(|i| matched.get(*i))
            .filter_map(|m| items.iter().position(|i| i.id == m.id))
            .min();
        let mut done = first_failed.unwrap_or(items.len());
        let mut give_up = false;
        if let Some(at) = first_failed {
            let own = &pipe.source_parameters[spec::source_member(source)];
            let retries = own["MaximumRetryAttempts"].as_i64().unwrap_or(-1);
            let age = own["MaximumRecordAgeInSeconds"].as_i64().unwrap_or(-1);
            let too_old = age >= 0 && self.now_ms() - items[at].arrived_ms > age * 1000;
            give_up = too_old || (retries >= 0 && i64::from(position.failures) >= retries);
            if give_up {
                let why = outcome.error.clone().unwrap_or_default();
                let rest: Vec<&Item> = items[at..].iter().collect();
                self.dead_letter(sb, source, pipe, &rest, &why).await;
                done = items.len();
            }
        }
        let shard = items[0].shard.clone();
        let last = done.checked_sub(1).map(|i| items[i].id.clone());
        self.moved(sb, key, pipe, |p| {
            if let Some(last) = last {
                p.shards.insert(shard, last);
            }
            p.waiting_since_ms = None;
            if first_failed.is_some() && !give_up {
                self.backoff(p);
            } else {
                p.failures = 0;
                p.retry_at_ms = 0;
            }
        });
    }
}

async fn poll(me: Weak<Pipes>, sb: SandboxId, generation: u64) {
    loop {
        {
            let Some(s) = me.upgrade() else { return };
            if !s.current(generation) {
                return;
            }
            for (key, pipe, source, watermark) in s.ready(&sb) {
                let (me, sb) = (s.clone(), sb.clone());
                tokio::spawn(async move {
                    me.batch(&sb, &key, &pipe, source, watermark).await;
                    if me.current(generation) {
                        held(&me.runner.busy).remove(&(sb.0.clone(), key));
                    }
                });
            }
            let mut running = held(&s.runner.running);
            if !s.current(generation) {
                return;
            }
            if !s.any_running(&sb) {
                running.remove(&sb.0);
                return;
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_see_inside_json_text() {
        let patterns = [json!({"body": {"n": [1]}})];
        let ok = |body: &str| accepted(&patterns, Source::Queue, &json!({ "body": body }));
        assert!(ok(r#"{"n": 1}"#));
        assert!(!ok(r#"{"n": 2}"#));
        assert!(!ok("plain"));
        let kinesis = json!({"data": "eyJuIjogMX0="});
        assert!(accepted(
            &[json!({"data": {"n": [1]}})],
            Source::Kinesis,
            &kinesis
        ));
    }
}
