//! Snapshots and seek. A topic keeps a log of what was published to it while a subscription
//! can still ask for it again: with `messageRetentionDuration`, `retainAckedMessages` or a
//! snapshot. A snapshot holds a copy of the unacknowledged messages of its subscription.

use crate::messages::{self, invalid, not_found};
use crate::{filter, schemas, PubSub};
use mcle_engine_queue::{Config, Message, NewMessage};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};

const LIFETIME: i64 = 7 * 24 * 3600;

fn log_key(topic: &str) -> String {
    format!("pubsub-log/{topic}")
}

fn snap_key(name: &str) -> String {
    format!("pubsub-snap/{name}")
}

fn precondition(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("FAILED_PRECONDITION")
}

fn time_of(v: &Value) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(v.as_str()?, &Rfc3339).ok()
}

fn published(m: &Message) -> (Value, OffsetDateTime) {
    let v: Value = serde_json::from_str(&m.body).unwrap_or_default();
    let t = time_of(&v["publishTime"]).unwrap_or(m.sent);
    (v, t)
}

fn copy(m: &Message) -> NewMessage {
    NewMessage {
        body: m.body.clone(),
        meta: json!({}),
        delay: None,
        group: m.group.clone(),
        dedup: None,
        id: Some(m.id.clone()),
    }
}

impl PubSub {
    fn snapshots_of(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        let now = self.host.clock.now();
        let mut all = self.generic.engine().list(&ctx.sandbox, "snapshot", "");
        all.retain(|s| time_of(&s.body["expireTime"]).is_some_and(|t| t > now));
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    fn snapshot(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.snapshots_of(ctx)
            .into_iter()
            .find(|s| s.id == name)
            .ok_or_else(|| not_found(name.rsplit('/').next().unwrap_or(name)))
    }

    fn topic_retention(&self, ctx: &RequestContext, topic: &str) -> Option<u64> {
        let t = self.record(ctx, "topic", topic)?;
        messages::seconds(&t.body["messageRetentionDuration"])
    }

    fn open_log(&self, ctx: &RequestContext, topic: &str) -> Result<String, CloudError> {
        let k = log_key(topic);
        let retention = self
            .topic_retention(ctx, topic)
            .unwrap_or(0)
            .max(LIFETIME as u64);
        let config = Config {
            retention,
            ..Config::default()
        };
        self.queues
            .create(&ctx.sandbox, &k, config)
            .map_err(messages::engine_err)?;
        Ok(k)
    }

    /// Keeps a published message for a later seek, when one could ask for it.
    pub(crate) fn log_published(
        &self,
        ctx: &RequestContext,
        topic: &str,
        msg: &Value,
        id: &str,
    ) -> Result<(), CloudError> {
        let wanted = self.topic_retention(ctx, topic).is_some()
            || self
                .subscriptions(ctx, topic)
                .iter()
                .any(|s| s.body["retainAckedMessages"].as_bool() == Some(true))
            || self
                .snapshots_of(ctx)
                .iter()
                .any(|s| s.body["topic"] == topic);
        if !wanted {
            return Ok(());
        }
        let k = self.open_log(ctx, topic)?;
        let message = NewMessage {
            body: msg.to_string(),
            meta: json!({}),
            id: Some(id.to_string()),
            group: msg["orderingKey"].as_str().map(str::to_string),
            ..NewMessage::default()
        };
        self.queues
            .send(&ctx.sandbox, &k, message)
            .map_err(messages::engine_err)?;
        Ok(())
    }

    pub(crate) fn drop_log(&self, ctx: &RequestContext, topic: &str) {
        self.queues.remove(&ctx.sandbox, &log_key(topic));
    }

    pub(crate) fn snapshot_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        match op {
            "projects.snapshots.create" => self.create_snapshot(ctx, name, &input.body),
            "projects.snapshots.get" => Ok(self.snapshot(ctx, name)?.body),
            "projects.snapshots.list" => {
                let prefix = format!("{name}/snapshots/");
                let items = self
                    .snapshots_of(ctx)
                    .into_iter()
                    .filter(|s| s.id.starts_with(&prefix))
                    .map(|s| s.body)
                    .collect();
                Ok(schemas::page(input, "snapshots", items))
            }
            "projects.snapshots.patch" => {
                let snap = self.snapshot(ctx, name)?;
                let patch = &input.body["snapshot"];
                let mut body = snap.body.clone();
                let mask = input.body["updateMask"].as_str().unwrap_or_default();
                if mask.is_empty() {
                    return Err(invalid("The update_mask in the request is required."));
                }
                for field in mask.split(',') {
                    match field.trim() {
                        "labels" => body["labels"] = patch["labels"].clone(),
                        "expireTime" | "expire_time" => {
                            body["expireTime"] = patch["expireTime"].clone();
                        }
                        f => return Err(invalid(format!("Invalid update_mask field: {f}"))),
                    }
                }
                Ok(engine.replace(sb, snap, body)?.body)
            }
            "projects.snapshots.delete" => {
                self.snapshot(ctx, name)?;
                engine.delete(sb, "snapshot", name);
                self.queues.remove(sb, &snap_key(name));
                Ok(json!({}))
            }
            "projects.topics.snapshots.list" | "projects.topics.subscriptions.list" => {
                let topic = name.trim_end_matches('/');
                if self.record(ctx, "topic", topic).is_none() {
                    return Err(not_found(topic.rsplit('/').next().unwrap_or(topic)));
                }
                let (field, names): (_, Vec<Value>) = if op.contains(".snapshots.") {
                    let all = self.snapshots_of(ctx);
                    let of_topic = all.iter().filter(|s| s.body["topic"] == topic);
                    ("snapshots", of_topic.map(|s| json!(s.id)).collect())
                } else {
                    let all = self.subscriptions(ctx, topic);
                    let attached = all
                        .iter()
                        .filter(|s| s.body["detached"].as_bool() != Some(true));
                    ("subscriptions", attached.map(|s| json!(s.id)).collect())
                };
                Ok(schemas::page(input, field, names))
            }
            "projects.subscriptions.detach" => {
                let sub = self.subscription(ctx, name)?;
                let mut body = sub.body.clone();
                body["detached"] = json!(true);
                body["pushConfig"] = json!({});
                engine.replace(sb, sub, body)?;
                self.queues.remove(sb, &messages::key(name));
                Ok(json!({}))
            }
            _ => Err(CloudError::not_implemented("pubsub", op)),
        }
    }

    fn create_snapshot(
        &self,
        ctx: &RequestContext,
        name: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let source = body["subscription"].as_str().unwrap_or_default();
        let sub = self.subscription(ctx, source)?;
        if sub.body["detached"].as_bool() == Some(true) {
            return Err(precondition("Subscription is detached."));
        }
        let topic = sub.body["topic"].as_str().unwrap_or_default().to_string();
        if self.snapshot(ctx, name).is_ok() {
            return Err(CloudError::new(
                ErrorKind::AlreadyExists,
                "Resource already exists in the project.",
            )
            .with_code("ALREADY_EXISTS"));
        }
        let k = self.queue(ctx, &sub)?;
        let backlog = self
            .queues
            .browse(&ctx.sandbox, &k, 0, usize::MAX)
            .map_err(messages::engine_err)?;
        let now = self.host.clock.now();
        let oldest = backlog.iter().map(|m| published(m).1).min().unwrap_or(now);
        let expire = now + Duration::seconds(LIFETIME) - (now - oldest);
        if expire - now < Duration::hours(1) {
            return Err(precondition(
                "The subscription's oldest message is too old for a snapshot.",
            ));
        }
        let log = self.open_log(ctx, &topic)?;
        let seq = self
            .queues
            .browse(&ctx.sandbox, &log, 0, usize::MAX)
            .map_err(messages::engine_err)?
            .last()
            .map_or(0, |m| m.seq);

        let mut snap = json!({
            "name": name,
            "topic": topic,
            "expireTime": expire.format(&Rfc3339).unwrap_or_default(),
        });
        if body["labels"].is_object() {
            snap["labels"] = body["labels"].clone();
        }
        let engine = self.generic.engine();
        engine.delete(&ctx.sandbox, "snapshot", name);
        let target = CrudTarget {
            id: name.to_string(),
            name: name.rsplit('/').next().unwrap_or(name).to_string(),
            parent: name.rsplit_once("/snapshots/").map_or("", |p| p.0).into(),
        };
        engine.create(&ctx.sandbox, "snapshot", &target, snap.clone())?;
        let sk = snap_key(name);
        self.queues.remove(&ctx.sandbox, &sk);
        let config = Config {
            retention: LIFETIME as u64,
            meta: json!({ "logSeq": seq }),
            ..Config::default()
        };
        self.queues
            .create(&ctx.sandbox, &sk, config)
            .map_err(messages::engine_err)?;
        for m in &backlog {
            self.queues
                .send(&ctx.sandbox, &sk, copy(m))
                .map_err(messages::engine_err)?;
        }
        Ok(snap)
    }

    pub(crate) fn seek(
        &self,
        ctx: &RequestContext,
        sub: &CrudRecord,
        body: &Value,
    ) -> Result<Value, CloudError> {
        if sub.body["detached"].as_bool() == Some(true) {
            return Err(precondition("Subscription is detached."));
        }
        let sb = &ctx.sandbox;
        let topic = sub.body["topic"].as_str().unwrap_or_default();
        let k = self.queue(ctx, sub)?;
        let browse = |key: &str, from: u64| {
            self.queues
                .browse(sb, key, from, usize::MAX)
                .unwrap_or_default()
        };
        let wanted: Vec<Message> = if let Some(name) = body["snapshot"].as_str() {
            let snap = self.snapshot(ctx, name)?;
            if snap.body["topic"].as_str() != Some(topic) {
                return Err(invalid(
                    "The subscription's topic is different from that of the snapshot.",
                ));
            }
            let sk = snap_key(name);
            let seq = self
                .queues
                .config(sb, &sk)
                .and_then(|c| c.meta["logSeq"].as_u64())
                .unwrap_or(0);
            let mut all = browse(&sk, 0);
            all.extend(browse(&log_key(topic), seq + 1));
            all
        } else {
            let time = time_of(&body["time"])
                .ok_or_else(|| invalid("Seek needs a time or a snapshot."))?;
            let mut all = browse(&k, 0);
            let retain = sub.body["retainAckedMessages"].as_bool() == Some(true);
            let retention = self.topic_retention(ctx, topic);
            if retain || retention.is_some() {
                let keep = retention
                    .or_else(|| messages::seconds(&sub.body["messageRetentionDuration"]))
                    .unwrap_or(LIFETIME as u64);
                let mut from = self.host.clock.now() - Duration::seconds(keep as i64);
                if retention.is_none() {
                    from = from.max(sub.created);
                }
                let log = browse(&log_key(topic), 0);
                all.extend(log.into_iter().filter(|m| published(m).1 >= from));
            }
            all.retain(|m| published(m).1 >= time);
            all
        };

        let matches = |m: &Message| {
            let Some(f) = sub.body["filter"].as_str().filter(|f| !f.is_empty()) else {
                return true;
            };
            let attributes = messages::attrs(&published(m).0);
            filter::parse(f).is_ok_and(|f| f.matches(&attributes))
        };
        let mut replay = BTreeMap::new();
        for m in wanted.into_iter().filter(|m| matches(m)) {
            replay.insert((published(&m).1, m.id.clone()), m);
        }
        self.queues.purge(sb, &k).map_err(messages::engine_err)?;
        let endpoint = sub.body["pushConfig"]["pushEndpoint"]
            .as_str()
            .filter(|e| !e.is_empty());
        for m in replay.values() {
            match endpoint {
                Some(url) => self.push(ctx, sub, url, &published(m).0),
                None => {
                    self.queues
                        .send(sb, &k, copy(m))
                        .map_err(messages::engine_err)?;
                }
            }
        }
        Ok(json!({}))
    }
}
