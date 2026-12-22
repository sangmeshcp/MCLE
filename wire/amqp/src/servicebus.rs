use crate::Conn;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use fe2o3_amqp::link::{Receiver, Sender};
use fe2o3_amqp::Sendable;
use fe2o3_amqp_types::messaging::message::__private::{Deserializable, Serializable};
use fe2o3_amqp_types::messaging::{
    annotations::OwnedKey, Body, DeliveryAnnotations, Header, Message, MessageAnnotations, Outcome,
};
use fe2o3_amqp_types::primitives::{Array, Binary, OrderedMap, Symbol, Timestamp, Uuid, Value};
use mcle_engine_crud::CrudEngine;
use mcle_engine_queue::{Config, DeadLetter, Message as Stored, NewMessage, QueueEngine};
use mcle_sdk::{Host, SandboxId};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::Notify;

pub(crate) const PREFIX: &str = "servicebus/";
const DLQ: &str = "/$deadletterqueue";
const BATCH_FORMAT: u32 = 0x8001_3700;
const LOCK_TOKEN: &str = "x-opt-lock-token";

type Reply = Result<Value, (i32, String)>;

/// Where a lock token points: the queue and the receipt of the receive that took the lock.
#[derive(Clone)]
struct Lock {
    sandbox: SandboxId,
    key: String,
    receipt: String,
}

pub(crate) struct ServiceBus {
    host: Host,
    queues: QueueEngine,
    crud: CrudEngine,
    sent: Notify,
    locks: Mutex<HashMap<[u8; 16], Lock>>,
    scheduled: Mutex<HashMap<(SandboxId, String, i64), String>>,
}

fn sym(k: &str) -> OwnedKey {
    OwnedKey::Symbol(Symbol::from(k))
}

fn ms(t: OffsetDateTime) -> Timestamp {
    Timestamp::from_milliseconds((t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn uuid(bytes: [u8; 16]) -> Value {
    let mut enc = vec![0x98];
    enc.extend(bytes);
    serde_amqp::from_slice::<Uuid>(&enc)
        .map_or(Value::Binary(Binary::from(bytes.to_vec())), Value::Uuid)
}

/// The delivery tag behind a lock token from a client. Clients read the tag as a GUID in
/// mixed-endian (.NET) byte order and send it back as a standard UUID.
fn token_bytes(v: &Value) -> Option<[u8; 16]> {
    let mut b: [u8; 16] = match v {
        Value::Uuid(u) => *u.as_inner(),
        Value::Binary(b) => return b.as_ref().try_into().ok(),
        Value::String(s) => {
            let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
            let mut out = [0u8; 16];
            for (i, b) in out.iter_mut().enumerate() {
                *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
            }
            out
        }
        _ => return None,
    };
    b[..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    Some(b)
}

fn get<'a>(map: &'a Value, k: &str) -> Option<&'a Value> {
    match map {
        Value::Map(m) => m
            .get(&Value::String(k.to_string()))
            .or_else(|| m.get(&Value::Symbol(Symbol::from(k)))),
        _ => None,
    }
}

fn items(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.0.clone(),
        Some(Value::List(l)) => l.clone(),
        Some(other) => vec![other.clone()],
        None => Vec::new(),
    }
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    let mut m = OrderedMap::new();
    for (k, v) in entries {
        m.insert(Value::String(k.to_string()), v);
    }
    Value::Map(m)
}

fn int(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Long(n) => Some(*n),
        Value::Int(n) => Some(i64::from(*n)),
        Value::Uint(n) => Some(i64::from(*n)),
        Value::Ulong(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

fn text(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Symbol(s) => Some(s.as_str().to_string()),
        _ => None,
    }
}

fn encode(msg: &Message<Body<Value>>) -> String {
    B64.encode(serde_amqp::to_vec(&Serializable(msg)).unwrap_or_default())
}

pub(crate) fn decode(bytes: &[u8]) -> Option<Message<Body<Value>>> {
    serde_amqp::from_slice::<Deserializable<Message<Body<Value>>>>(bytes)
        .ok()
        .map(|m| m.0)
}

/// Parses an ISO 8601 duration such as `PT1M` or `PT30S` into seconds.
fn iso_secs(s: &str) -> Option<u64> {
    let t = s.strip_prefix("PT")?;
    let (mut total, mut num) = (0f64, String::new());
    for c in t.chars() {
        match c {
            'H' | 'M' | 'S' => {
                let n: f64 = num.parse().ok()?;
                total += n * match c {
                    'H' => 3600.0,
                    'M' => 60.0,
                    _ => 1.0,
                };
                num.clear();
            }
            _ => num.push(c),
        }
    }
    Some(total as u64)
}

/// An entity path as clients address it: `queue`, `topic/Subscriptions/sub`, either with
/// `/$DeadLetterQueue`.
fn key(path: &str) -> String {
    let p = path.trim_matches('/').to_ascii_lowercase();
    format!("{PREFIX}{p}")
}

impl ServiceBus {
    pub(crate) fn new(host: &Host) -> Self {
        ServiceBus {
            host: host.clone(),
            queues: QueueEngine::new(host),
            crud: CrudEngine::new(host),
            sent: Notify::new(),
            locks: Mutex::new(HashMap::new()),
            scheduled: Mutex::new(HashMap::new()),
        }
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn arm(&self, sb: &SandboxId, ty: &str, suffix: &str) -> Option<serde_json::Value> {
        self.crud
            .list(sb, ty, "")
            .into_iter()
            .find(|r| r.id.to_ascii_lowercase().ends_with(suffix))
            .map(|r| r.body)
    }

    /// Creates the entity's queue and its dead-letter queue on first use, with the lock
    /// duration and delivery count declared through ARM.
    fn ensure(&self, sb: &SandboxId, path: &str) -> String {
        let k = key(path);
        if self.queues.exists(sb, &k) {
            return k;
        }
        let base = k.strip_suffix(DLQ).unwrap_or(&k).to_string();
        let rel = base.trim_start_matches(PREFIX);
        let props = match rel.split_once("/subscriptions/") {
            Some((t, s)) => self.arm(
                sb,
                "subscription",
                &format!("/topics/{t}/subscriptions/{s}"),
            ),
            None => self.arm(sb, "queue", &format!("/queues/{rel}")),
        }
        .map(|b| b["properties"].clone())
        .unwrap_or_default();
        let lock = props["lockDuration"]
            .as_str()
            .and_then(iso_secs)
            .unwrap_or(60);
        let max = props["maxDeliveryCount"].as_u64().unwrap_or(10) as u32;
        let dlq = format!("{base}{DLQ}");
        let plain = Config {
            visibility: lock,
            retention: 14 * 86400,
            ..Config::default()
        };
        let _ = self.queues.create(sb, &dlq, plain.clone());
        let _ = self.queues.create(
            sb,
            &base,
            Config {
                dead_letter: Some(DeadLetter {
                    queue: dlq,
                    max_receives: max,
                }),
                ..plain
            },
        );
        k
    }

    /// The subscriptions of topic `name`, declared through ARM or already in use.
    fn subscriptions(&self, sb: &SandboxId, name: &str) -> Vec<String> {
        let mut subs: Vec<String> = self
            .crud
            .list(sb, "subscription", "")
            .into_iter()
            .filter_map(|r| {
                let id = r.id.to_ascii_lowercase();
                let (_, rest) = id.split_once("/topics/")?;
                let (t, s) = rest.split_once("/subscriptions/")?;
                (t == name).then(|| format!("{t}/subscriptions/{s}"))
            })
            .collect();
        let prefix = format!("{PREFIX}{name}/subscriptions/");
        for (k, _) in self.queues.list(sb, &prefix) {
            let p = k.trim_start_matches(PREFIX).to_string();
            if !k.ends_with(DLQ) && !subs.contains(&p) {
                subs.push(p);
            }
        }
        subs
    }

    fn is_topic(&self, sb: &SandboxId, name: &str) -> bool {
        !name.contains('/')
            && (!self.subscriptions(sb, name).is_empty()
                || self.arm(sb, "topic", &format!("/topics/{name}")).is_some())
    }

    /// The queues a message sent to `path` lands in: the entity itself, or every subscription
    /// of a topic.
    fn targets(&self, sb: &SandboxId, path: &str) -> Vec<String> {
        let name = path.trim_matches('/').to_ascii_lowercase();
        if self.is_topic(sb, &name) {
            self.subscriptions(sb, &name)
                .iter()
                .map(|s| self.ensure(sb, s))
                .collect()
        } else {
            vec![self.ensure(sb, &name)]
        }
    }

    fn enqueue(&self, sb: &SandboxId, path: &str, msg: &Message<Body<Value>>) -> Vec<i64> {
        let delay = msg
            .message_annotations
            .as_ref()
            .and_then(|a| a.0.get(&sym("x-opt-scheduled-enqueue-time")))
            .and_then(|v| match v {
                Value::Timestamp(t) => Some(t.milliseconds()),
                _ => None,
            })
            .map(|at| {
                let now = (self.now().unix_timestamp_nanos() / 1_000_000) as i64;
                ((at - now).max(0) as u64).div_ceil(1000)
            });
        let mut seqs = Vec::new();
        for k in self.targets(sb, path) {
            let m = NewMessage {
                body: encode(msg),
                meta: json!({}),
                delay,
                ..NewMessage::default()
            };
            if let Ok(sent) = self.queues.send(sb, &k, m) {
                seqs.push(sent.seq as i64);
                if delay.is_some() {
                    if let Ok(mut s) = self.scheduled.lock() {
                        s.insert((sb.clone(), k.clone(), sent.seq as i64), sent.id);
                    }
                }
            }
        }
        self.sent.notify_waiters();
        seqs
    }

    pub(crate) async fn produce(&self, mut r: Receiver, addr: &str, st: &Conn) {
        loop {
            let d = match r.recv::<Body<Value>>().await {
                Ok(d) => d,
                Err(e) => {
                    tracing::debug!(error = ?e, "service bus sender link closed");
                    break;
                }
            };
            let sb = st.sandbox();
            let outer = d.message().clone();
            let batch = *d.message_format() == Some(BATCH_FORMAT);
            let messages: Vec<Message<Body<Value>>> = match (&outer.body, batch) {
                (Body::Data(items), true) => items.iter().filter_map(|x| decode(&x.0)).collect(),
                _ => vec![outer],
            };
            for m in &messages {
                self.enqueue(&sb, addr, m);
            }
            let _ = r.accept(&d).await;
        }
        let _ = r.close().await;
    }

    fn lock(&self, sb: &SandboxId, k: &str, m: &Stored) -> [u8; 16] {
        let mut token = [0u8; 16];
        token.copy_from_slice(&self.host.ids.alnum(16).as_bytes()[..16]);
        if let (Some(receipt), Ok(mut l)) = (m.receipt.clone(), self.locks.lock()) {
            l.insert(
                token,
                Lock {
                    sandbox: sb.clone(),
                    key: k.to_string(),
                    receipt,
                },
            );
        }
        token
    }

    fn delivered(&self, m: &Stored, token: Option<[u8; 16]>) -> Message<Body<Value>> {
        let raw = B64.decode(&m.body).unwrap_or_default();
        let mut msg = decode(&raw).unwrap_or_else(|| Message::builder().body(Body::Empty).build());
        let mut header = msg
            .header
            .take()
            .unwrap_or_else(|| Header::builder().build());
        header.delivery_count = m.receives.saturating_sub(1);
        msg.header = Some(header);
        let mut ann = msg.message_annotations.take().unwrap_or_default();
        ann.0
            .insert(sym("x-opt-sequence-number"), Value::Long(m.seq as i64));
        ann.0
            .insert(sym("x-opt-enqueued-time"), Value::Timestamp(ms(m.sent)));
        if token.is_some() {
            ann.0.insert(
                sym("x-opt-locked-until"),
                Value::Timestamp(ms(m.visible_at)),
            );
        }
        if let Some(origin) = &m.origin {
            ann.0.insert(
                sym("x-opt-deadletter-source"),
                Value::String(origin.trim_start_matches(PREFIX).to_string()),
            );
        }
        msg.message_annotations = Some(MessageAnnotations(ann.0));
        if let Some(t) = token {
            let mut da = OrderedMap::new();
            da.insert(sym(LOCK_TOKEN), uuid(t));
            msg.delivery_annotations = Some(DeliveryAnnotations(da));
        }
        msg
    }

    pub(crate) async fn consume(self: &Arc<Self>, mut s: Sender, addr: &str, st: &Conn) {
        let sb = st.sandbox();
        let k = self.ensure(&sb, addr);
        let settled = st.presettled(s.name());
        let mut held: Vec<[u8; 16]> = Vec::new();
        loop {
            let notified = self.sent.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let got = match self.queues.receive(&sb, &k, 1, None) {
                Ok(g) => g,
                Err(_) => break,
            };
            let Some(m) = got.into_iter().next() else {
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                    _ = s.on_detach() => break,
                }
                continue;
            };
            let receipt = m.receipt.clone().unwrap_or_default();
            tracing::debug!(queue = %k, seq = m.seq, receives = m.receives, "service bus delivery");
            if settled {
                let _ = self.queues.delete(&sb, &k, &receipt);
                let out = Sendable::builder()
                    .message(self.delivered(&m, None))
                    .settled(true)
                    .build();
                if s.send_batchable(out).await.is_err() {
                    break;
                }
                continue;
            }
            let token = self.lock(&sb, &k, &m);
            held.retain(|t| self.locks.lock().is_ok_and(|l| l.contains_key(t)));
            held.push(token);
            let out = Sendable::builder()
                .message(self.delivered(&m, Some(token)))
                .build();
            match s.send_batchable(out).await {
                Ok(fut) => {
                    let bus = self.clone();
                    let sniff = st.sniff();
                    tokio::spawn(async move {
                        if let Ok(outcome) = fut.await {
                            bus.settle(token, outcome);
                            if let Ok(mut seen) = sniff.lock() {
                                seen.settled += 1;
                            }
                        }
                    });
                }
                Err(_) => {
                    let _ = self.queues.change_visibility(&sb, &k, &receipt, 0);
                    break;
                }
            }
        }
        let _ = s.close().await;
        st.settlements_applied().await;
        // Locks die with the link; deliveries still unsettled go back unread.
        for t in held {
            self.disposition(t, "released", None, None);
        }
    }

    fn take_lock(&self, token: &[u8; 16]) -> Option<Lock> {
        self.locks.lock().ok()?.remove(token)
    }

    fn settle(&self, token: [u8; 16], outcome: Outcome) {
        match outcome {
            Outcome::Accepted(_) => self.disposition(token, "completed", None, None),
            Outcome::Rejected(r) => {
                let info = r.error.as_ref().and_then(|e| e.info.as_ref());
                let field = |n: &str| {
                    info.and_then(|i| i.get(&Symbol::from(n)))
                        .and_then(|v| text(Some(v)))
                };
                let reason = field("DeadLetterReason");
                let desc = field("DeadLetterErrorDescription")
                    .or_else(|| r.error.as_ref().and_then(|e| e.description.clone()));
                self.disposition(token, "suspended", reason, desc)
            }
            Outcome::Released(_) => self.disposition(token, "released", None, None),
            _ => self.disposition(token, "abandoned", None, None),
        };
    }

    /// Completes, abandons or dead-letters the message locked by `token`.
    fn disposition(
        &self,
        token: [u8; 16],
        status: &str,
        reason: Option<String>,
        desc: Option<String>,
    ) -> bool {
        let Some(l) = self.take_lock(&token) else {
            return false;
        };
        tracing::debug!(queue = %l.key, status, "service bus settlement");
        let (sb, k) = (&l.sandbox, &l.key);
        let exhausted = || {
            let max = self
                .queues
                .config(sb, k)
                .and_then(|c| c.dead_letter)?
                .max_receives;
            let m = self.queues.update(sb, k, &l.receipt, |_| {}).ok()?;
            Some(m.receives >= max)
        };
        let (status, reason, desc) = if status == "abandoned" && exhausted() == Some(true) {
            (
                "suspended",
                Some("MaxDeliveryCountExceeded".to_string()),
                Some("Message could not be consumed after maximum delivery attempts.".to_string()),
            )
        } else {
            (status, reason, desc)
        };
        match status {
            "completed" => self.queues.delete(sb, k, &l.receipt).unwrap_or(false),
            "abandoned" => self.queues.change_visibility(sb, k, &l.receipt, 0).is_ok(),
            // Never handed to the application, so it does not count as a delivery.
            "released" => {
                let _ = self.queues.update(sb, k, &l.receipt, |m| {
                    m.receives = m.receives.saturating_sub(1);
                });
                self.queues.change_visibility(sb, k, &l.receipt, 0).is_ok()
            }
            _ => {
                let Ok(m) = self.queues.update(sb, k, &l.receipt, |_| {}) else {
                    return false;
                };
                let mut msg = self.delivered(&m, None);
                msg.delivery_annotations = None;
                let mut ap = msg.application_properties.take().unwrap_or_default();
                ap.0.insert(
                    "DeadLetterReason".into(),
                    fe2o3_amqp_types::primitives::SimpleValue::String(reason.unwrap_or_default()),
                );
                ap.0.insert(
                    "DeadLetterErrorDescription".into(),
                    fe2o3_amqp_types::primitives::SimpleValue::String(desc.unwrap_or_default()),
                );
                msg.application_properties = Some(ap);
                let base = k.strip_suffix(DLQ).unwrap_or(k);
                let dlq = format!("{base}{DLQ}");
                let sent = self.queues.send(
                    sb,
                    &dlq,
                    NewMessage {
                        body: encode(&msg),
                        meta: json!({}),
                        ..NewMessage::default()
                    },
                );
                let ok = sent.is_ok() && self.queues.delete(sb, k, &l.receipt).unwrap_or(false);
                self.sent.notify_waiters();
                ok
            }
        }
    }

    /// The entity's `$management` node.
    pub(crate) fn management(
        &self,
        sb: &SandboxId,
        node: &str,
        op: Option<&str>,
        body: &Value,
    ) -> Reply {
        let path = node.trim_end_matches("$management").trim_end_matches('/');
        let name = path.to_ascii_lowercase();
        let k = if self.is_topic(sb, &name) {
            key(path)
        } else {
            self.ensure(sb, path)
        };
        match op.unwrap_or_default() {
            "com.microsoft:renew-lock" => {
                let mut out = Vec::new();
                for t in items(get(body, "lock-tokens")) {
                    let lock = token_bytes(&t)
                        .and_then(|b| self.locks.lock().ok()?.get(&b).cloned())
                        .ok_or((410, "The lock supplied is invalid.".to_string()))?;
                    let cfg = self
                        .queues
                        .config(&lock.sandbox, &lock.key)
                        .unwrap_or_default();
                    let m = self
                        .queues
                        .change_visibility(&lock.sandbox, &lock.key, &lock.receipt, cfg.visibility)
                        .map_err(|_| (410, "The lock supplied is invalid.".to_string()))?;
                    out.push(Value::Timestamp(ms(m.visible_at)));
                }
                Ok(map(vec![("expirations", Value::Array(Array::from(out)))]))
            }
            "com.microsoft:update-disposition" => {
                let status = text(get(body, "disposition-status")).unwrap_or_default();
                for t in items(get(body, "lock-tokens")) {
                    let ok = token_bytes(&t).is_some_and(|b| {
                        self.disposition(
                            b,
                            &status,
                            text(get(body, "deadletter-reason")),
                            text(get(body, "deadletter-description")),
                        )
                    });
                    if !ok {
                        return Err((410, "The lock supplied is invalid.".to_string()));
                    }
                }
                Ok(Value::Null)
            }
            "com.microsoft:peek-message" => {
                let from = int(get(body, "from-sequence-number")).unwrap_or(0);
                let count = int(get(body, "message-count")).unwrap_or(1).max(1) as usize;
                let msgs: Vec<Value> = self
                    .queues
                    .browse(sb, &k, from.max(0) as u64, count)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|m| {
                        let raw = serde_amqp::to_vec(&Serializable(&self.delivered(&m, None)))
                            .unwrap_or_default();
                        map(vec![("message", Value::Binary(Binary::from(raw)))])
                    })
                    .collect();
                if msgs.is_empty() {
                    return Err((204, "No messages".to_string()));
                }
                Ok(map(vec![("messages", Value::List(msgs))]))
            }
            "com.microsoft:schedule-message" => {
                let mut seqs = Vec::new();
                for entry in items(get(body, "messages")) {
                    let msg = match get(&entry, "message") {
                        Some(Value::Binary(b)) => decode(b.as_ref()),
                        _ => None,
                    }
                    .ok_or((400, "bad message".to_string()))?;
                    seqs.extend(self.enqueue(sb, path, &msg));
                }
                Ok(map(vec![(
                    "sequence-numbers",
                    Value::Array(Array::from(
                        seqs.into_iter().map(Value::Long).collect::<Vec<_>>(),
                    )),
                )]))
            }
            "com.microsoft:cancel-scheduled-message" => {
                for v in items(get(body, "sequence-numbers")) {
                    let Some(seq) = int(Some(&v)) else { continue };
                    let mut sched = self
                        .scheduled
                        .lock()
                        .map_err(|_| (500, "lock".to_string()))?;
                    let hits: Vec<(SandboxId, String, i64)> = sched
                        .keys()
                        .filter(|(s, q, n)| {
                            s == sb
                                && *n == seq
                                && (q == &k || q.starts_with(&format!("{k}/subscriptions/")))
                        })
                        .cloned()
                        .collect();
                    for h in hits {
                        if let Some(id) = sched.remove(&h) {
                            let _ = self.queues.delete_id(sb, &h.1, &id);
                        }
                    }
                }
                Ok(Value::Null)
            }
            other => Err((501, format!("operation {other} is not supported"))),
        }
    }
}
