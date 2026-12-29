#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids, WORK_REQUEST};
use mcle_engine_queue::{Config, DeadLetter, Message, NewMessage, QueueEngine, QueueError};
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

static KINDS: [Kind; 2] = [
    Kind::new("Queue", "Queues", "queueId", "queue", "ACTIVE"),
    // A consumer group reads its own copy of each message put while it is enabled.
    Kind::new(
        "ConsumerGroup",
        "ConsumerGroups",
        "consumerGroupId",
        "consumergroup",
        "ACTIVE",
    ),
];

/// Queues are OCID records; their messages live in the queue engine under `oci-queue/{id}`,
/// and dead-lettered ones under `oci-queue/{id}/dlq`.
pub struct Queues {
    ocids: Ocids,
    queues: QueueEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Queues {
        ocids: Ocids::new(host),
        queues: QueueEngine::new(host),
        host: host.clone(),
    })
}

fn key(id: &str) -> String {
    format!("oci-queue/{id}")
}

fn dlq(id: &str) -> String {
    format!("oci-queue/{id}/dlq")
}

fn group_key(queue: &str, group: &str) -> String {
    format!("oci-queue/{queue}/group/{group}")
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    if kind.noun == "ConsumerGroup" {
        return Ok(());
    }
    defaults(
        b,
        json!({
            "retentionInSeconds": 86400,
            "visibilityInSeconds": 30,
            "timeoutInSeconds": 30,
            "deadLetterQueueDeliveryCount": 0,
            "channelConsumptionLimit": 100,
            "customEncryptionKeyId": null,
        }),
    );
    let check = |k: &str, lo: u64, hi: u64| match b.get(k).and_then(Value::as_u64) {
        Some(v) if v < lo || v > hi => {
            Err(ocid::invalid(format!("{k} must be between {lo} and {hi}")))
        }
        _ => Ok(()),
    };
    check("retentionInSeconds", 10, 604_800)?;
    check("visibilityInSeconds", 0, 43_200)?;
    check("timeoutInSeconds", 0, 30)?;
    check("deadLetterQueueDeliveryCount", 0, 20)
}

fn config(q: &Value) -> Config {
    let id = q["id"].as_str().unwrap_or_default();
    let count = q["deadLetterQueueDeliveryCount"].as_u64().unwrap_or(0) as u32;
    Config {
        visibility: q["visibilityInSeconds"].as_u64().unwrap_or(30),
        retention: q["retentionInSeconds"].as_u64().unwrap_or(86400),
        dead_letter: (count > 0).then(|| DeadLetter {
            queue: dlq(id),
            max_receives: count,
        }),
        ..Config::default()
    }
}

fn engine_err(id: &str) -> impl Fn(QueueError) -> CloudError + '_ {
    move |e| match e {
        QueueError::NoSuchQueue => ocid::not_found("Queue", id),
        QueueError::NotInFlight => ocid::not_found("Message", id),
        e => CloudError::internal(format!("{e:?}")),
    }
}

fn ts(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

impl Queues {
    /// The queue's engine queues, created or brought in line with its settings.
    fn sync(&self, sb: &SandboxId, q: &Value) -> Result<String, CloudError> {
        let id = q["id"].as_str().unwrap_or_default();
        let (k, d) = (key(id), dlq(id));
        let want = config(q);
        let retention = want.retention;
        if !self.queues.exists(sb, &d) {
            let c = Config {
                retention,
                ..Config::default()
            };
            self.queues.create(sb, &d, c).map_err(engine_err(id))?;
        }
        if !self.queues.exists(sb, &k) {
            self.queues.create(sb, &k, want).map_err(engine_err(id))?;
        } else if self.queues.config(sb, &k).as_ref() != Some(&want) {
            self.queues
                .configure(sb, &k, |c| *c = want.clone())
                .map_err(engine_err(id))?;
        }
        Ok(k)
    }

    fn groups(&self, sb: &SandboxId, queue: &str) -> Vec<Value> {
        let mut groups = self.ocids.list_in(sb, &KINDS[1]);
        groups.retain(|g| g["queueId"] == queue);
        groups
    }

    /// The group's engine queue, which dead-letters to the queue's dead letter queue.
    fn sync_group(&self, sb: &SandboxId, q: &Value, g: &Value) -> Result<String, CloudError> {
        let queue = q["id"].as_str().unwrap_or_default();
        let k = group_key(queue, g["id"].as_str().unwrap_or_default());
        let mut want = config(q);
        if let Some(n) = g["deadLetterQueueDeliveryCount"].as_u64() {
            want.dead_letter = (n > 0).then(|| DeadLetter {
                queue: dlq(queue),
                max_receives: n as u32,
            });
        }
        if !self.queues.exists(sb, &k) {
            self.queues
                .create(sb, &k, want)
                .map_err(engine_err(queue))?;
        }
        Ok(k)
    }

    fn message_id(&self) -> u64 {
        (self.host.ids.uuid().as_u128() % 1_000_000_000_000_000) as u64
    }

    fn expires(&self, m: &Message, retention: u64) -> String {
        ts(m.sent + time::Duration::seconds(retention as i64))
    }

    fn put(&self, sb: &SandboxId, q: &Value, k: &str, body: &Value) -> Result<Value, CloudError> {
        let msgs = body["messages"].as_array().cloned().unwrap_or_default();
        if msgs.is_empty() || msgs.len() > 20 {
            return Err(ocid::invalid("messages must hold between 1 and 20 entries"));
        }
        let retention = q["retentionInSeconds"].as_u64().unwrap_or(86400);
        let queue = q["id"].as_str().unwrap_or_default();
        let mut keys = vec![k.to_string()];
        for g in self.groups(sb, queue) {
            if g["isEnabled"] != false {
                keys.push(self.sync_group(sb, q, &g)?);
            }
        }
        let mut out = Vec::new();
        for m in msgs {
            let content = m["content"].as_str().unwrap_or_default();
            if content.is_empty() || content.len() > 128 * 1024 {
                return Err(ocid::invalid("content must be between 1 byte and 128 KiB"));
            }
            let id = self.message_id();
            let mut meta = m["metadata"].clone();
            if meta.is_null() {
                meta = json!({});
            }
            if meta["channelId"].is_null() {
                meta["channelId"] = json!("");
            }
            for k in &keys {
                self.queues
                    .send(
                        sb,
                        k,
                        NewMessage {
                            body: content.to_string(),
                            meta: meta.clone(),
                            delay: None,
                            group: None,
                            dedup: None,
                            id: Some(id.to_string()),
                        },
                    )
                    .map_err(engine_err(k))?;
            }
            let expire = self.host.clock.now() + time::Duration::seconds(retention as i64);
            out.push(json!({"id": id, "expireAfter": ts(expire)}));
        }
        Ok(json!({"messages": out}))
    }

    async fn get(
        &self,
        sb: &SandboxId,
        q: &Value,
        k: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let num = |n: &str| input.query(n).and_then(|v| v.parse::<u64>().ok());
        let limit = num("limit").unwrap_or(1);
        if !(1..=32).contains(&limit) {
            return Err(ocid::invalid("limit must be between 1 and 32"));
        }
        let visibility = num("visibilityInSeconds");
        let timeout = num("timeoutInSeconds")
            .or(q["timeoutInSeconds"].as_u64())
            .unwrap_or(30)
            .min(30);
        let retention = q["retentionInSeconds"].as_u64().unwrap_or(86400);
        let end = self.host.clock.now() + time::Duration::seconds(timeout as i64);
        loop {
            let got = self
                .queues
                .receive(sb, k, limit as usize, visibility)
                .map_err(engine_err(k))?;
            if !got.is_empty() || self.host.clock.now() >= end {
                let messages: Vec<Value> = got
                    .iter()
                    .map(|m| {
                        json!({
                            "id": m.id.parse::<u64>().unwrap_or_default(),
                            "content": m.body,
                            "receipt": m.receipt,
                            "deliveryCount": m.receives,
                            "visibleAfter": ts(m.visible_at),
                            "expireAfter": self.expires(m, retention),
                            "metadata": m.meta,
                        })
                    })
                    .collect();
                return Ok(json!({"messages": messages}));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn update_one(
        &self,
        sb: &SandboxId,
        k: &str,
        receipt: &str,
        secs: u64,
    ) -> Result<Value, CloudError> {
        let m = self
            .queues
            .change_visibility(sb, k, receipt, secs)
            .map_err(engine_err(receipt))?;
        Ok(json!({"id": m.id.parse::<u64>().unwrap_or_default(), "visibleAfter": ts(m.visible_at)}))
    }

    fn delete_one(&self, sb: &SandboxId, k: &str, receipt: &str) -> Result<(), CloudError> {
        if self
            .queues
            .delete(sb, k, receipt)
            .map_err(engine_err(receipt))?
        {
            Ok(())
        } else {
            Err(ocid::not_found("Message", receipt))
        }
    }

    fn stats(&self, sb: &SandboxId, k: &str) -> Value {
        let s = self.queues.stats(sb, k).ok();
        let size: usize = self
            .queues
            .peek(sb, k, usize::MAX)
            .map(|m| m.iter().map(|m| m.body.len()).sum())
            .unwrap_or(0);
        json!({
            "visibleMessages": s.as_ref().map_or(0, |s| s.visible),
            "inFlightMessages": s.as_ref().map_or(0, |s| s.in_flight),
            "sizeInBytes": size,
        })
    }

    async fn data(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("queueId").unwrap_or_default();
        let q = self.ocids.get(ctx, &KINDS[0], id)?;
        let sb = &ctx.sandbox;
        let mut k = self.sync(sb, &q)?;
        if let Some(group) = input.query("consumerGroupId").filter(|g| !g.is_empty()) {
            let group = self
                .groups(sb, id)
                .into_iter()
                .find(|g| g["id"] == group)
                .ok_or_else(|| ocid::not_found("ConsumerGroup", group))?;
            if op == "PutMessages" {
                return Err(ocid::invalid(
                    "Messages are put on the queue, not on a group",
                ));
            }
            k = self.sync_group(sb, &q, &group)?;
        }
        let receipt = input.param("messageReceipt").unwrap_or_default();
        let body = match op {
            "PutMessages" => self.put(sb, &q, &k, &input.body)?,
            "GetMessages" => self.get(sb, &q, &k, input).await?,
            "DeleteMessage" => {
                self.delete_one(sb, &k, receipt)?;
                return Ok(OpOutput::empty(200));
            }
            "UpdateMessage" => {
                let secs = input.body["visibilityInSeconds"].as_u64().unwrap_or(0);
                self.update_one(sb, &k, receipt, secs)?
            }
            "DeleteMessages" | "UpdateMessages" => {
                let entries = input.body["entries"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if entries.is_empty() || entries.len() > 20 {
                    return Err(ocid::invalid("entries must hold between 1 and 20 items"));
                }
                let mut failures = 0;
                let mut out = Vec::new();
                for e in entries {
                    let r = e["receipt"].as_str().unwrap_or_default();
                    let res = if op == "DeleteMessages" {
                        self.delete_one(sb, &k, r).map(|()| json!({}))
                    } else {
                        let secs = e["visibilityInSeconds"].as_u64().unwrap_or(0);
                        self.update_one(sb, &k, r, secs)
                    };
                    out.push(res.unwrap_or_else(|err| {
                        failures += 1;
                        json!({"errorCode": err.http_status, "errorMessage": err.message})
                    }));
                }
                json!({"clientFailures": failures, "serverFailures": 0, "entries": out})
            }
            "ListChannels" => {
                let channels: std::collections::BTreeSet<String> = self
                    .queues
                    .peek(sb, &k, usize::MAX)
                    .map_err(engine_err(id))?
                    .iter()
                    .filter_map(|m| m.meta["channelId"].as_str().map(str::to_string))
                    .filter(|c| !c.is_empty())
                    .collect();
                json!({"items": channels})
            }
            "GetStats" => json!({"queue": self.stats(sb, &k), "dlq": self.stats(sb, &dlq(id))}),
            _ => return Err(CloudError::not_implemented("queue", op)),
        };
        Ok(OpOutput::json(body))
    }

    fn consumer_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if input.body["filter"].as_str().is_some_and(|f| !f.is_empty()) {
            return Err(ocid::invalid(
                "MCLE does not support consumer group filters",
            ));
        }
        let mut input = input.clone();
        if op == "CreateConsumerGroup" {
            let q = self.ocids.inherit(
                ctx,
                &KINDS[0],
                &mut input.body,
                "queueId",
                &["compartmentId", "deadLetterQueueDeliveryCount"],
            )?;
            if input.body["isEnabled"].is_null() {
                input.body["isEnabled"] = json!(true);
            }
            self.ocids
                .refuse_duplicate(ctx, &KINDS[1], &input.body, "displayName", "queueId")?;
            self.sync(&ctx.sandbox, &q)?;
        }
        if op == "ListConsumerGroups" {
            let items = self.ocids.list(ctx, &KINDS[1], &input);
            return Ok(OpOutput::json(json!({"items": items})));
        }
        let id = input.param("consumerGroupId").unwrap_or_default();
        let before = match op {
            "DeleteConsumerGroup" => Some(self.ocids.get(ctx, &KINDS[1], id)?),
            _ => None,
        };
        let out = self
            .ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("queue", op)))?;
        if let Some(g) = before {
            let queue = g["queueId"].as_str().unwrap_or_default();
            self.queues.remove(&ctx.sandbox, &group_key(queue, id));
        }
        Ok(match op {
            "GetConsumerGroup" => out,
            _ => OpOutput {
                status: 202,
                body: mcle_sdk::Body::Empty,
                ..out
            },
        })
    }

    fn admin(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("queueId").unwrap_or_default();
        if op.contains("ConsumerGroup") {
            return self.consumer_group(ctx, op, input);
        }
        match op {
            "CreateQueue" => {
                let mut b = input.body.as_object().cloned().unwrap_or_default();
                fill(&KINDS[0], &mut b)?;
                let region = Ocids::region(ctx);
                b.insert(
                    "messagesEndpoint".into(),
                    json!(format!(
                        "https://cell-1.queue.messaging.{region}.oci.oraclecloud.com"
                    )),
                );
                b.insert("timeUpdated".into(), json!(self.ocids.now()));
                let v = self.ocids.create(ctx, &KINDS[0], b)?;
                self.sync(&ctx.sandbox, &v)?;
                let wr = self.ocids.work_request(ctx, &KINDS[0], "CREATED", &v)?;
                Ok(OpOutput::json_status(202, v).with_header(WORK_REQUEST, wr))
            }
            "ListQueues" => {
                let mut items = self.ocids.list(ctx, &KINDS[0], input);
                if let Some(n) = input.query("displayName") {
                    items.retain(|q| q["displayName"] == n);
                }
                Ok(OpOutput::json(json!({"items": items})))
            }
            "UpdateQueue" | "DeleteQueue" => {
                let out = self
                    .ocids
                    .serve(ctx, &KINDS, op, input, &fill)
                    .unwrap_or_else(|| Err(CloudError::not_implemented("queue", op)))?;
                if op == "DeleteQueue" {
                    for g in self.groups(&ctx.sandbox, id) {
                        let group = g["id"].as_str().unwrap_or_default();
                        self.queues.remove(&ctx.sandbox, &group_key(id, group));
                        self.ocids.delete(ctx, &KINDS[1], group)?;
                    }
                    self.queues.remove(&ctx.sandbox, &key(id));
                    self.queues.remove(&ctx.sandbox, &dlq(id));
                } else {
                    let q = self.ocids.get(ctx, &KINDS[0], id)?;
                    self.sync(&ctx.sandbox, &q)?;
                }
                Ok(OpOutput { status: 202, ..out })
            }
            "PurgeQueue" => {
                let q = self.ocids.get(ctx, &KINDS[0], id)?;
                let k = self.sync(&ctx.sandbox, &q)?;
                let which = input.body["purgeType"].as_str().unwrap_or("NORMAL");
                if matches!(which, "NORMAL" | "BOTH") {
                    self.queues
                        .purge(&ctx.sandbox, &k)
                        .map_err(engine_err(id))?;
                }
                if matches!(which, "DLQ" | "BOTH") {
                    self.queues
                        .purge(&ctx.sandbox, &dlq(id))
                        .map_err(engine_err(id))?;
                }
                let wr = self.ocids.work_request(ctx, &KINDS[0], "UPDATED", &q)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ListWorkRequests" => Ok(OpOutput::json(
                json!({"items": self.ocids.work_requests(ctx, input.query("compartmentId"))}),
            )),
            "ListWorkRequestErrors" | "ListWorkRequestLogs" => self
                .ocids
                .serve_work_requests(ctx, "GetWorkRequest", input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("queue", op)))
                .map(|_| OpOutput::json(json!({"items": []}))),
            _ => self
                .ocids
                .serve_work_requests(ctx, op, input)
                .or_else(|| self.ocids.serve(ctx, &KINDS, op, input, &fill))
                .unwrap_or_else(|| Err(CloudError::not_implemented("queue", op))),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Queues {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.plane == mcle_sdk::Plane::Data {
            self.data(ctx, meta.name, &input).await
        } else {
            // One change at a time: a handler reads records, changes them and writes them back.
            static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _turn = TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.admin(ctx, meta.name, &input)
        }
    }
}

impl Inspector for Queues {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.queues
            .list(sb, "oci-queue/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.strip_prefix("oci-queue/").unwrap_or(&key).to_string();
                Container::new(Some(CloudId::OCI), "queue", ContainerKind::Queue, name, key)
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        self.queues.inspect(sb, id, limit)
    }
}
