//! Event source mappings (SQS queues polled into batches) and pushed invocations from other
//! services over the relay.

use crate::{invalid, not_found, now_iso, parse_name, scope, Lambda};
use mcle_cloud_aws::targets::{self, Call};
use mcle_runtime::Functions;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

pub const ESM_NS: &str = "lambda-esm";
pub const INVOKE_KIND: &str = "aws:lambda:Invoke";

#[derive(Default)]
pub struct Pollers {
    running: Mutex<HashSet<(String, String)>>,
    /// Raised when state is replaced; pollers started before then stop.
    generation: AtomicU64,
}

impl Pollers {
    fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::SeqCst) == generation
    }
}

fn queue_key(arn: &str) -> Option<String> {
    let p: Vec<&str> = arn.split(':').collect();
    (p.len() >= 6 && p[2] == "sqs").then(|| format!("sqs/{}/{}/{}", p[4], p[3], p[5]))
}

fn epoch(host: &mcle_sdk::Host) -> f64 {
    host.clock.now().unix_timestamp_nanos() as f64 / 1e9
}

impl Lambda {
    fn esm(&self, sb: &SandboxId, id: &str) -> Result<Value, CloudError> {
        self.host
            .state
            .get(ESM_NS, sb, id)
            .ok_or_else(|| not_found(format!("The resource you requested does not exist. (Service: Lambda, Status Code: 404, Request ID: {id})")))
    }

    fn esm_view(v: &Value) -> Value {
        crate::public(v)
    }

    pub(crate) fn esm_op(
        self: &Arc<Self>,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let b = &input.body;
        Ok(match op {
            "CreateEventSourceMapping" => {
                let source = b["EventSourceArn"].as_str().ok_or_else(|| invalid("Unrecognized event source, must be kinesis, dynamodb stream, sqs, msk, documentdb or mq"))?;
                let key = queue_key(source).ok_or_else(|| {
                    invalid("Unsupported event source type. Only SQS queues are polled.")
                })?;
                if !self.queues.exists(sb, &key) {
                    return Err(invalid(format!("Error occurred while ReceiveMessage. SQS Error Code: AWS.SimpleQueueService.NonExistentQueue. SQS Error Message: The specified queue does not exist ({source})")));
                }
                let (name, q) = parse_name(b["FunctionName"].as_str().unwrap_or_default());
                let rec = self.record(ctx, &name)?;
                let mut arn = rec.body["FunctionArn"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if let Some(q) = q {
                    arn = format!("{arn}:{q}");
                }
                let id = self.host.ids.uuid().to_string();
                let enabled = b["Enabled"] != false;
                let esm = json!({
                    "UUID": id,
                    "EventSourceArn": source,
                    "FunctionArn": arn,
                    "BatchSize": b["BatchSize"].as_u64().unwrap_or(10),
                    "MaximumBatchingWindowInSeconds": b["MaximumBatchingWindowInSeconds"].as_u64().unwrap_or(0),
                    "FunctionResponseTypes": b["FunctionResponseTypes"].as_array().cloned().unwrap_or_default(),
                    "State": if enabled { "Enabled" } else { "Disabled" },
                    "StateTransitionReason": "USER_INITIATED",
                    "LastModified": epoch(&self.host),
                    "_queue": key,
                    "_scope": ctx.scope,
                });
                self.host.state.put(ESM_NS, sb, &id, esm.clone());
                self.ensure_pollers(sb);
                let mut out = Self::esm_view(&esm);
                out["State"] = json!(if enabled { "Creating" } else { "Disabled" });
                OpOutput::json_status(202, out)
            }
            "GetEventSourceMapping" => OpOutput::json(Self::esm_view(
                &self.esm(sb, input.param("UUID").unwrap_or_default())?,
            )),
            "ListEventSourceMappings" => {
                let want_fn = input.query("FunctionName").map(|n| parse_name(n).0);
                let want_src = input.query("EventSourceArn");
                let list: Vec<Value> = self
                    .host
                    .state
                    .list(ESM_NS, sb, "")
                    .into_iter()
                    .map(|(_, v)| v)
                    .filter(|v| want_src.is_none_or(|s| v["EventSourceArn"] == s))
                    .filter(|v| {
                        want_fn.as_ref().is_none_or(|n| {
                            parse_name(v["FunctionArn"].as_str().unwrap_or_default()).0 == *n
                        })
                    })
                    .map(|v| Self::esm_view(&v))
                    .collect();
                OpOutput::json(json!({ "EventSourceMappings": list }))
            }
            "UpdateEventSourceMapping" => {
                let id = input.param("UUID").unwrap_or_default();
                let mut esm = self.esm(sb, id)?;
                for k in [
                    "BatchSize",
                    "MaximumBatchingWindowInSeconds",
                    "FunctionResponseTypes",
                ] {
                    if !b[k].is_null() {
                        esm[k] = b[k].clone();
                    }
                }
                if let Some(e) = b["Enabled"].as_bool() {
                    esm["State"] = json!(if e { "Enabled" } else { "Disabled" });
                }
                if let Some(f) = b["FunctionName"].as_str() {
                    let rec = self.record(ctx, &parse_name(f).0)?;
                    esm["FunctionArn"] = rec.body["FunctionArn"].clone();
                }
                esm["LastModified"] = json!(epoch(&self.host));
                self.host.state.put(ESM_NS, sb, id, esm.clone());
                self.ensure_pollers(sb);
                OpOutput::json_status(202, Self::esm_view(&esm))
            }
            "DeleteEventSourceMapping" => {
                let id = input.param("UUID").unwrap_or_default();
                let mut esm = self.esm(sb, id)?;
                self.host.state.delete(ESM_NS, sb, id);
                esm["State"] = json!("Deleting");
                OpOutput::json_status(202, Self::esm_view(&esm))
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }

    /// Replaces the pollers of the previous state with those of the mappings in `sandboxes`.
    pub(crate) fn restart_pollers(self: &Arc<Self>, sandboxes: &[SandboxId]) {
        {
            let mut running = self
                .pollers
                .running
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            self.pollers.generation.fetch_add(1, Ordering::SeqCst);
            running.clear();
        }
        for sb in sandboxes {
            self.ensure_pollers(sb);
        }
    }

    /// Starts a poller for each enabled mapping in `sb` that has none.
    pub(crate) fn ensure_pollers(self: &Arc<Self>, sb: &SandboxId) {
        let Ok(rt) = tokio::runtime::Handle::try_current() else {
            return;
        };
        for (id, esm) in self.host.state.list(ESM_NS, sb, "") {
            if esm["State"] != "Enabled" {
                continue;
            }
            let key = (sb.0.clone(), id.clone());
            let generation = {
                let mut running = self
                    .pollers
                    .running
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if !running.insert(key) {
                    continue;
                }
                self.pollers.generation.load(Ordering::SeqCst)
            };
            let me = Arc::downgrade(self);
            let sb = sb.clone();
            rt.spawn(async move {
                poll(me, sb, id, generation).await;
            });
        }
    }
}

async fn poll(me: Weak<Lambda>, sb: SandboxId, id: String, generation: u64) {
    loop {
        let Some(lam) = me.upgrade() else { return };
        if !lam.pollers.current(generation) {
            return;
        }
        let esm = lam
            .host
            .state
            .get(ESM_NS, &sb, &id)
            .filter(|e| e["State"] == "Enabled");
        let Some(esm) = esm else {
            let mut running = lam
                .pollers
                .running
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if lam.pollers.current(generation) {
                running.remove(&(sb.0.clone(), id));
            }
            return;
        };
        let key = esm["_queue"].as_str().unwrap_or_default().to_string();
        let batch = esm["BatchSize"].as_u64().unwrap_or(10).clamp(1, 10_000) as usize;
        // Only a queue with something to read costs a call, so an idle mapping leaves no trace.
        if !lam.queues.stats(&sb, &key).is_ok_and(|s| s.visible > 0) {
            drop(lam);
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let source = esm["EventSourceArn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let region = source.split(':').nth(3).unwrap_or_default().to_string();
        let records = match lam.read_batch(&sb, &id, &esm, batch).await {
            Ok(records) => records,
            Err(e) => {
                if lam.pollers.current(generation) {
                    lam.record_result(&sb, &id, &format!("PROBLEM: {}", e.message));
                }
                drop(lam);
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        if records.is_empty() {
            drop(lam);
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        let receipts: Vec<(String, String)> = records
            .iter()
            .map(|r| {
                let of = |k: &str| r[k].as_str().unwrap_or_default().to_string();
                (of("messageId"), of("receiptHandle"))
            })
            .collect();
        let ctx = esm_context(&esm, &sb, &lam.host);
        let out = match lam.prepare(
            &ctx,
            esm["FunctionArn"].as_str().unwrap_or_default(),
            json!({ "Records": records }),
        ) {
            Some(inv) => Some(Functions::global().invoke_in(lam.origin(&sb), &inv).await),
            None => None,
        };
        // The receipts belong to state that has since been replaced.
        if !lam.pollers.current(generation) {
            return;
        }
        let Some(out) = out else {
            continue;
        };
        if out.error.is_some() {
            continue;
        }
        let failed: HashSet<String> = if esm["FunctionResponseTypes"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t == "ReportBatchItemFailures"))
        {
            serde_json::from_slice::<Value>(&out.payload)
                .ok()
                .and_then(|v| v["batchItemFailures"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|f| f["itemIdentifier"].as_str().map(str::to_string))
                .collect()
        } else {
            HashSet::new()
        };
        let done: Vec<&str> = receipts
            .iter()
            .filter(|(id, _)| !failed.contains(id))
            .map(|(_, receipt)| receipt.as_str())
            .collect();
        let result = match lam.delete_batch(&sb, &id, &esm, &done).await {
            Ok(()) => "OK".to_string(),
            Err(e) => format!("PROBLEM: {}", e.message),
        };
        if lam.pollers.current(generation) {
            lam.record_result(&sb, &id, &result);
        }
    }
}

impl Lambda {
    fn record_result(&self, sb: &SandboxId, id: &str, result: &str) {
        let Some(mut esm) = self.host.state.get(ESM_NS, sb, id) else {
            return;
        };
        if esm["LastProcessingResult"] != result {
            esm["LastProcessingResult"] = json!(result);
            self.host.state.put(ESM_NS, sb, id, esm);
        }
    }

    /// Calls SQS on the queue of `esm` as the execution role of its function.
    async fn queue_call(
        &self,
        sb: &SandboxId,
        id: &str,
        esm: &Value,
        op: &str,
        mut body: Value,
    ) -> Result<Value, CloudError> {
        let source = esm["EventSourceArn"].as_str().unwrap_or_default();
        let (name, q) = parse_name(esm["FunctionArn"].as_str().unwrap_or_default());
        let ctx = esm_context(esm, sb, &self.host);
        let rec = self.record(&ctx, &name)?;
        let (cfg, _) = self.resolve(&rec, q.as_deref())?;
        let role = cfg["Role"].as_str().unwrap_or_default();
        let parts: Vec<&str> = source.split(':').collect();
        let part = |i: usize| parts.get(i).copied().unwrap_or_default();
        let base = self.host.config().public_base_url;
        body["QueueUrl"] = json!(format!(
            "{}/{}/{}",
            base.trim_end_matches('/'),
            part(4),
            part(5)
        ));
        let who = targets::As {
            sandbox: sb,
            principal: targets::role_principal(role, "lambda", &name, source),
            origin: targets::resource_id(&format!(
                "arn:aws:lambda:{}:{}:event-source-mapping:{id}",
                part(3),
                part(4)
            )),
            depth: 1,
        };
        targets::invoke(&self.host, who, source, Call::new("sqs", op, body))
            .await
            .map(|out| targets::response_json(&out))
    }

    /// Up to `size` messages of the queue, as the records of an event.
    async fn read_batch(
        &self,
        sb: &SandboxId,
        id: &str,
        esm: &Value,
        size: usize,
    ) -> Result<Vec<Value>, CloudError> {
        let source = esm["EventSourceArn"].as_str().unwrap_or_default();
        let region = source.split(':').nth(3).unwrap_or_default();
        let mut records = Vec::new();
        while records.len() < size {
            let body = json!({
                "MaxNumberOfMessages": (size - records.len()).min(10),
                "AttributeNames": ["All"],
                "MessageAttributeNames": ["All"],
            });
            let out = match self.queue_call(sb, id, esm, "ReceiveMessage", body).await {
                Ok(out) => out,
                // What is already received is delivered.
                Err(_) if !records.is_empty() => break,
                Err(e) => return Err(e),
            };
            let Some(messages) = out["Messages"].as_array().filter(|m| !m.is_empty()) else {
                break;
            };
            for m in messages {
                let attributes: serde_json::Map<String, Value> = m["MessageAttributes"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| (k.clone(), targets::recase(v, false)))
                    .collect();
                records.push(json!({
                    "messageId": m["MessageId"],
                    "receiptHandle": m["ReceiptHandle"],
                    "body": m["Body"],
                    "attributes": m["Attributes"],
                    "messageAttributes": attributes,
                    "md5OfBody": m["MD5OfBody"],
                    "eventSource": "aws:sqs",
                    "eventSourceARN": source,
                    "awsRegion": region,
                }));
            }
        }
        Ok(records)
    }

    async fn delete_batch(
        &self,
        sb: &SandboxId,
        id: &str,
        esm: &Value,
        receipts: &[&str],
    ) -> Result<(), CloudError> {
        for chunk in receipts.chunks(10) {
            let entries: Vec<Value> = chunk
                .iter()
                .enumerate()
                .map(|(i, r)| json!({"Id": i.to_string(), "ReceiptHandle": r}))
                .collect();
            let body = json!({ "Entries": entries });
            self.queue_call(sb, id, esm, "DeleteMessageBatch", body)
                .await?;
        }
        Ok(())
    }
}

fn esm_context(esm: &Value, sb: &SandboxId, host: &mcle_sdk::Host) -> RequestContext {
    RequestContext {
        request_id: host.ids.uuid().to_string(),
        sandbox: sb.clone(),
        cloud: mcle_sdk::CloudId::AWS,
        service: "lambda".into(),
        op: "Invoke".into(),
        principal: mcle_sdk::Principal::anonymous(),
        scope: serde_json::from_value(esm["_scope"].clone()).unwrap_or(mcle_sdk::Scope::Aws {
            account: "000000000000".into(),
            region: "us-east-1".into(),
        }),
        // The address of this run: a restart on `--port 0` moves it.
        public_base_url: host.config().public_base_url,
        protocol: String::new(),
        api_version: None,
    }
}

impl Lambda {
    /// An invocation built for `target` (a name or ARN, optionally qualified).
    pub(crate) fn prepare(
        &self,
        ctx: &RequestContext,
        target: &str,
        payload: Value,
    ) -> Option<mcle_runtime::Invocation> {
        self.prepare_raw(ctx, target, bytes::Bytes::from(payload.to_string()))
    }

    pub(crate) fn prepare_raw(
        &self,
        ctx: &RequestContext,
        target: &str,
        payload: bytes::Bytes,
    ) -> Option<mcle_runtime::Invocation> {
        let (name, q) = parse_name(target);
        let rec = self.record(ctx, &name).ok()?;
        let (cfg, version) = self.resolve(&rec, q.as_deref()).ok()?;
        let input = OpInput {
            raw: payload,
            ..Default::default()
        };
        Some(self.invocation(ctx, &rec, &cfg, &version, &input))
    }
}

/// Registers the relay handler other services send invocations to.
pub fn register(lam: &Arc<Lambda>) {
    let me = Arc::downgrade(lam);
    mcle_engine_pubsub::relay::on(&lam.host, "lambda", INVOKE_KIND, move |ctx, input| {
        let Some(lam) = me.upgrade() else {
            return Ok(());
        };
        let target = input["FunctionName"].as_str().unwrap_or_default();
        let inv = lam
            .prepare(ctx, target, input["Payload"].clone())
            .ok_or_else(|| not_found(format!("Function not found: {target}")))?;
        let origin = lam.origin(&ctx.sandbox);
        tokio::spawn(async move {
            Functions::global().invoke_in(origin, &inv).await;
        });
        Ok(())
    });
    let _ = (now_iso, scope);
}
