use crate::{filter, PubSub};
use base64::Engine as _;
use mcle_engine_pubsub::{Push, Retry};
use mcle_engine_queue::{Config, Message, NewMessage, QueueError};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

const DELETED_TOPIC: &str = "_deleted-topic_";

pub(crate) fn not_found(what: &str) -> CloudError {
    CloudError::not_found(format!("Resource not found (resource={what}).")).with_code("NOT_FOUND")
}

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("INVALID_ARGUMENT")
}

fn short(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// Seconds in a protobuf duration such as `"604800s"`.
pub(crate) fn seconds(v: &Value) -> Option<u64> {
    let s = v.as_str()?.strip_suffix('s')?;
    s.parse::<f64>().ok().map(|f| f as u64)
}

pub(crate) fn key(sub: &str) -> String {
    format!("pubsub/{sub}")
}

pub(crate) fn engine_err(e: QueueError) -> CloudError {
    match e {
        QueueError::NoSuchQueue => not_found("subscription"),
        e => CloudError::internal(format!("{e:?}")),
    }
}

fn config(sub: &Value) -> Config {
    Config {
        visibility: sub["ackDeadlineSeconds"].as_u64().unwrap_or(10),
        retention: seconds(&sub["messageRetentionDuration"]).unwrap_or(604_800),
        fifo: sub["enableMessageOrdering"].as_bool().unwrap_or(false),
        ..Config::default()
    }
}

pub(crate) fn attrs(m: &Value) -> BTreeMap<String, String> {
    m["attributes"]
        .as_object()
        .map(|a| {
            a.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default()
}

impl PubSub {
    pub(crate) fn record(&self, ctx: &RequestContext, ty: &str, name: &str) -> Option<CrudRecord> {
        self.generic.engine().get(&ctx.sandbox, ty, name)
    }

    /// The subscription's queue, created or brought in line with its settings.
    pub(crate) fn queue(
        &self,
        ctx: &RequestContext,
        sub: &CrudRecord,
    ) -> Result<String, CloudError> {
        let k = key(&sub.id);
        let want = config(&sub.body);
        let sb = &ctx.sandbox;
        if !self.queues.exists(sb, &k) {
            self.queues.create(sb, &k, want).map_err(engine_err)?;
        } else if self.queues.config(sb, &k).as_ref() != Some(&want) {
            self.queues
                .configure(sb, &k, |c| *c = want.clone())
                .map_err(engine_err)?;
        }
        Ok(k)
    }

    pub(crate) fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    pub(crate) fn message_id(&self) -> String {
        (self.host.ids.uuid().as_u128() % 10_000_000_000_000_000).to_string()
    }

    pub(crate) fn before_crud(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        if op == "projects.subscriptions.create" {
            let topic = input.body["topic"].as_str().unwrap_or_default();
            if self.record(ctx, "topic", topic).is_none() {
                return Err(not_found(short(topic)));
            }
            if let Some(f) = input.body["filter"].as_str().filter(|f| !f.is_empty()) {
                filter::parse(f).map_err(|e| invalid(format!("Invalid filter: {e}")))?;
            }
        }
        match op {
            "projects.topics.create" => {
                self.check_schema_settings(ctx, &input.body["schemaSettings"])?;
            }
            "projects.topics.patch" => {
                self.check_schema_settings(ctx, &input.body["topic"]["schemaSettings"])?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn after_crud(&self, ctx: &RequestContext, op: &str, name: &str) {
        match op {
            "projects.subscriptions.delete" => {
                self.queues.remove(&ctx.sandbox, &key(name));
            }
            "projects.topics.delete" => {
                self.drop_log(ctx, name);
                for s in self.subscriptions(ctx, name) {
                    let mut body = s.body.clone();
                    body["topic"] = json!(DELETED_TOPIC);
                    let _ = self.generic.engine().replace(&ctx.sandbox, s, body);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn subscriptions(&self, ctx: &RequestContext, topic: &str) -> Vec<CrudRecord> {
        self.generic
            .engine()
            .list(&ctx.sandbox, "subscription", "")
            .into_iter()
            .filter(|s| s.body["topic"].as_str() == Some(topic))
            .collect()
    }

    pub(crate) async fn data_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        if op == "projects.topics.publish" {
            if self.record(ctx, "topic", name).is_none() {
                return Err(not_found(short(name)));
            }
            let msgs = input.body["messages"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if msgs.is_empty() {
                return Err(invalid("The request contains no messages."));
            }
            let mut ids = Vec::new();
            for m in &msgs {
                let empty = m["data"].as_str().is_none_or(str::is_empty)
                    && m["attributes"].as_object().is_none_or(Map::is_empty);
                if empty {
                    return Err(invalid("Some messages contain no data and no attributes."));
                }
                self.validate_published(ctx, name, m)?;
            }
            for m in msgs {
                ids.push(self.publish(ctx, name, m)?);
            }
            return Ok(json!({"messageIds": ids}));
        }
        let sub = self.subscription(ctx, name)?;
        if op == "projects.subscriptions.seek" {
            return self.seek(ctx, &sub, &input.body);
        }
        if op == "projects.subscriptions.pull" && sub.body["detached"].as_bool() == Some(true) {
            return Err(
                CloudError::new(ErrorKind::InvalidArgument, "Subscription is detached.")
                    .with_code("FAILED_PRECONDITION"),
            );
        }
        let k = self.queue(ctx, &sub)?;
        let sb = &ctx.sandbox;
        match op {
            "projects.subscriptions.pull" => self.pull(ctx, &sub, &k, &input.body).await,
            "projects.subscriptions.acknowledge" => {
                self.ack(ctx, &k, &ack_ids(&input.body)?);
                Ok(json!({}))
            }
            "projects.subscriptions.modifyAckDeadline" => {
                let secs = input.body["ackDeadlineSeconds"].as_u64().unwrap_or(0);
                check_deadline(secs)?;
                self.modify_deadline(ctx, &k, &ack_ids(&input.body)?, secs);
                Ok(json!({}))
            }
            "projects.subscriptions.modifyPushConfig" => {
                let push = match &input.body["pushConfig"] {
                    Value::Null => json!({}),
                    p => p.clone(),
                };
                self.generic
                    .engine()
                    .update::<CloudError>(sb, "subscription", &sub.id, |sub| {
                        let mut body = sub.body.clone();
                        body["pushConfig"] = push;
                        Ok(body)
                    })?;
                Ok(json!({}))
            }
            _ => Err(CloudError::not_implemented("pubsub", op)),
        }
    }

    pub(crate) fn subscription(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.record(ctx, "subscription", name)
            .ok_or_else(|| not_found(short(name)))
    }

    pub(crate) fn ack(&self, ctx: &RequestContext, k: &str, ids: &[String]) {
        for id in ids {
            let _ = self.queues.delete(&ctx.sandbox, k, id);
        }
    }

    pub(crate) fn modify_deadline(&self, ctx: &RequestContext, k: &str, ids: &[String], secs: u64) {
        for id in ids {
            let _ = self.queues.change_visibility(&ctx.sandbox, k, id, secs);
        }
    }

    /// Leases up to `max` messages for `visibility` seconds (the subscription's ack deadline
    /// when `None`), in `ReceivedMessage` form. Messages past their delivery attempts move to
    /// the dead letter topic instead.
    pub(crate) fn lease(
        &self,
        ctx: &RequestContext,
        sub: &CrudRecord,
        k: &str,
        max: usize,
        visibility: Option<u64>,
    ) -> Result<Vec<Value>, CloudError> {
        let dead = &sub.body["deadLetterPolicy"];
        let dead_topic = dead["deadLetterTopic"].as_str().filter(|t| !t.is_empty());
        let max_attempts = dead["maxDeliveryAttempts"].as_u64().unwrap_or(5) as u32;
        let got = self
            .queues
            .receive(&ctx.sandbox, k, max, visibility)
            .map_err(engine_err)?;
        let mut out = Vec::new();
        for m in got {
            if let Some(t) = dead_topic.filter(|_| m.receives > max_attempts) {
                let _ = self.queues.delete_id(&ctx.sandbox, k, &m.id);
                if let Ok(v) = serde_json::from_str::<Value>(&m.body) {
                    let _ = self.publish(
                        ctx,
                        t,
                        json!({"data": v["data"], "attributes": v["attributes"], "orderingKey": v["orderingKey"]}),
                    );
                }
                continue;
            }
            out.push(received(&m, dead_topic.is_some()));
        }
        Ok(out)
    }

    pub(crate) fn publish(
        &self,
        ctx: &RequestContext,
        topic: &str,
        m: Value,
    ) -> Result<String, CloudError> {
        let id = self.message_id();
        let mut msg = json!({
            "data": m["data"].as_str().unwrap_or_default(),
            "attributes": m["attributes"].as_object().cloned().unwrap_or_default(),
            "messageId": id,
            "publishTime": self.now(),
        });
        let ordering = m["orderingKey"].as_str().filter(|s| !s.is_empty());
        if let Some(o) = ordering {
            msg["orderingKey"] = json!(o);
        }
        if let Some(added) = self.validate_published(ctx, topic, &msg)? {
            for (k, v) in added {
                msg["attributes"][k] = json!(v);
            }
        }
        self.log_published(ctx, topic, &msg, &id)?;
        let a = attrs(&msg);
        for sub in self.subscriptions(ctx, topic) {
            if sub.body["detached"].as_bool() == Some(true) {
                continue;
            }
            if let Some(f) = sub.body["filter"].as_str().filter(|f| !f.is_empty()) {
                if !filter::parse(f).is_ok_and(|f| f.matches(&a)) {
                    continue;
                }
            }
            let endpoint = sub.body["pushConfig"]["pushEndpoint"]
                .as_str()
                .filter(|e| !e.is_empty());
            if let Some(url) = endpoint {
                self.push(ctx, &sub, url, &msg);
                continue;
            }
            let k = self.queue(ctx, &sub)?;
            let cfg = config(&sub.body);
            self.queues
                .send(
                    &ctx.sandbox,
                    &k,
                    NewMessage {
                        body: msg.to_string(),
                        meta: json!({}),
                        delay: None,
                        group: if cfg.fifo {
                            ordering.map(str::to_string)
                        } else {
                            None
                        },
                        dedup: None,
                        id: Some(id.clone()),
                    },
                )
                .map_err(engine_err)?;
        }
        self.trigger_functions(ctx, topic, &msg);
        let event = json!({
            "id": msg["messageId"],
            "source": format!("//pubsub.googleapis.com/{topic}"),
            "type": "google.cloud.pubsub.topic.v1.messagePublished",
            "time": msg["publishTime"],
            "data": {"message": msg},
        });
        mcle_engine_pubsub::relay::send(
            &self.host,
            ctx,
            &ctx.scope,
            mcle_cloud_gcp::EVENTARC_KIND,
            topic,
            json!({ "event": event }),
        );
        Ok(id)
    }

    /// Cloud Functions with a Pub/Sub `eventTrigger` on `topic` receive the message as a
    /// CloudEvent, as their Eventarc subscription would deliver it.
    fn trigger_functions(&self, ctx: &RequestContext, topic: &str, msg: &Value) {
        let functions = self
            .generic
            .engine()
            .list(&ctx.sandbox, "function", "projects/");
        for f in functions {
            if f.body["eventTrigger"]["pubsubTopic"].as_str() != Some(topic) {
                continue;
            }
            let id = f.id.rsplit('/').next().unwrap_or_default();
            let project = topic.split('/').nth(1).unwrap_or_default();
            let event = json!({
                "specversion": "1.0",
                "id": msg["messageId"],
                "source": format!("//pubsub.googleapis.com/{topic}"),
                "type": "google.cloud.pubsub.topic.v1.messagePublished",
                "datacontenttype": "application/json",
                "time": msg["publishTime"],
                "data": {"message": msg, "subscription": format!("projects/{project}/subscriptions/eventarc-{id}")},
            });
            mcle_engine_pubsub::relay::send(
                &self.host,
                ctx,
                &ctx.scope,
                "gcp:cloudfunctions:Invoke",
                &f.id,
                json!({"name": f.id, "event": event}),
            );
        }
    }

    pub(crate) fn push(&self, ctx: &RequestContext, sub: &CrudRecord, url: &str, msg: &Value) {
        let cfg = &sub.body["pushConfig"];
        let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
        let body = if cfg["noWrapper"].is_object() {
            if cfg["noWrapper"]["writeMetadata"].as_bool() == Some(true) {
                for (k, v) in attrs(msg) {
                    headers.push((format!("x-goog-pubsub-{k}"), v));
                }
            }
            let data = msg["data"].as_str().unwrap_or_default();
            let raw = base64::engine::general_purpose::STANDARD
                .decode(data)
                .unwrap_or_default();
            String::from_utf8_lossy(&raw).into_owned()
        } else {
            json!({"message": msg, "subscription": sub.id}).to_string()
        };
        let backoff = seconds(&sub.body["retryPolicy"]["minimumBackoff"]).unwrap_or(1);
        self.pusher.push(
            &ctx.sandbox,
            Push {
                method: String::new(),
                url: url.to_string(),
                headers,
                body,
            },
            Retry {
                retries: 3,
                backoff: Duration::from_millis(backoff.max(1) * 100),
            },
        );
    }

    async fn pull(
        &self,
        ctx: &RequestContext,
        sub: &CrudRecord,
        k: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let max = body["maxMessages"].as_u64().unwrap_or(0);
        if max == 0 {
            return Err(invalid("maxMessages must be positive."));
        }
        let wait = !body["returnImmediately"].as_bool().unwrap_or(false);
        let mut tries = 0;
        loop {
            let out = self.lease(ctx, sub, k, max as usize, None)?;
            tries += 1;
            if !out.is_empty() || !wait || tries >= 20 {
                return Ok(if out.is_empty() {
                    json!({})
                } else {
                    json!({"receivedMessages": out})
                });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn received(m: &Message, attempts: bool) -> Value {
    let msg: Value = serde_json::from_str(&m.body).unwrap_or_default();
    let mut r = json!({"ackId": m.receipt, "message": msg});
    if attempts {
        r["deliveryAttempt"] = json!(m.receives);
    }
    r
}

pub(crate) fn check_deadline(secs: u64) -> Result<(), CloudError> {
    if secs > 600 {
        return Err(invalid(format!(
            "Invalid ack deadline given: {secs}. The ack deadline must be between 0 and 600 seconds."
        )));
    }
    Ok(())
}

fn ack_ids(body: &Value) -> Result<Vec<String>, CloudError> {
    let ids: Vec<String> = body["ackIds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    if ids.is_empty() {
        return Err(invalid("No ack ids specified."));
    }
    Ok(ids)
}

/// Replaces a stored Pub/Sub message with the data and attributes the publisher sent.
pub(crate) fn unwrap(m: &mut mcle_sdk::inspect::InspectedMessage) {
    let Ok(stored) = serde_json::from_slice::<Value>(&m.body) else {
        return;
    };
    let data = stored["data"].as_str().unwrap_or_default();
    if let Ok(data) = base64::engine::general_purpose::STANDARD.decode(data) {
        m.body = data;
        m.attributes = attrs(&stored).into_iter().collect();
        m.key = stored["orderingKey"]
            .as_str()
            .filter(|k| !k.is_empty())
            .map(|k| k.as_bytes().to_vec());
    }
}
