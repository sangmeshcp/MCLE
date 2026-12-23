use crate::Conn;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use fe2o3_amqp::link::{Receiver, Sender};
use fe2o3_amqp::Sendable;
use fe2o3_amqp_types::messaging::message::__private::{Deserializable, Serializable};
use fe2o3_amqp_types::messaging::{
    annotations::OwnedKey, AmqpValue, ApplicationProperties, Body, Data, Message,
    MessageAnnotations,
};
use fe2o3_amqp_types::primitives::{
    Array, Binary, OrderedMap, SimpleValue, Symbol, Timestamp, Value,
};
use mcle_engine_crud::CrudEngine;
use mcle_engine_log::{Config, LogEngine, NewRecord, Record};
use mcle_sdk::{Host, SandboxId};
use serde_json::json;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::sync::Notify;

pub(crate) const PREFIX: &str = "kafka/";
const BATCH_FORMAT: u32 = 0x8001_3700;
const DEFAULT_PARTITIONS: u64 = 4;
const RETENTION_SECS: u64 = 7 * 86400;
const PARTITION_KEY: &str = "x-opt-partition-key";

pub(crate) struct EventHubs {
    logs: LogEngine,
    crud: CrudEngine,
    appended: Notify,
    next: AtomicU32,
}

fn key(hub: &str) -> String {
    format!("{PREFIX}{hub}")
}

fn millis(t: OffsetDateTime) -> i64 {
    (t.unix_timestamp_nanos() / 1_000_000) as i64
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    let mut m = OrderedMap::new();
    for (k, v) in entries {
        m.insert(Value::String(k.to_string()), v);
    }
    Value::Map(m)
}

fn annotation<'a>(msg: &'a Message<Body<Value>>, name: &str) -> Option<&'a Value> {
    msg.message_annotations
        .as_ref()?
        .0
        .get(&OwnedKey::Symbol(Symbol::from(name)))
}

/// The bytes Kafka clients see as the record value.
pub(crate) fn body_bytes(b: &Body<Value>) -> Vec<u8> {
    match b {
        Body::Data(batch) => batch.iter().flat_map(|d| d.0.to_vec()).collect(),
        Body::Value(AmqpValue(Value::String(s))) => s.clone().into_bytes(),
        Body::Value(AmqpValue(Value::Binary(b))) => b.to_vec(),
        Body::Value(v) => serde_amqp::to_vec(v).unwrap_or_default(),
        Body::Sequence(s) => serde_amqp::to_vec(s).unwrap_or_default(),
        Body::Empty => Vec::new(),
    }
}

pub(crate) fn simple_to_bytes(v: &SimpleValue) -> Vec<u8> {
    match v {
        SimpleValue::String(s) => s.clone().into_bytes(),
        SimpleValue::Symbol(s) => s.as_str().as_bytes().to_vec(),
        SimpleValue::Binary(b) => b.to_vec(),
        SimpleValue::Bool(b) => b.to_string().into_bytes(),
        SimpleValue::Int(i) => i.to_string().into_bytes(),
        SimpleValue::Long(i) => i.to_string().into_bytes(),
        SimpleValue::Uint(i) => i.to_string().into_bytes(),
        SimpleValue::Ulong(i) => i.to_string().into_bytes(),
        SimpleValue::Short(i) => i.to_string().into_bytes(),
        SimpleValue::Ushort(i) => i.to_string().into_bytes(),
        SimpleValue::Byte(i) => i.to_string().into_bytes(),
        SimpleValue::Ubyte(i) => i.to_string().into_bytes(),
        SimpleValue::Null => Vec::new(),
        other => format!("{other:?}").into_bytes(),
    }
}

/// Where a consumer starts, from the Event Hubs selector filter on its source.
enum Start {
    Offset(u64),
    Latest,
    Time(i64),
}

fn parse_filter(expr: &str) -> Option<Start> {
    let inclusive = expr.contains(">=");
    let (field, value) = expr.split_once('>')?;
    let value = value.trim_start_matches('=').trim().trim_matches('\'');
    if field.contains("x-opt-enqueued-time") {
        let ms: i64 = value.parse().ok()?;
        return Some(Start::Time(if inclusive { ms } else { ms + 1 }));
    }
    if value == "@latest" {
        return Some(Start::Latest);
    }
    let n: i64 = value.parse().ok()?;
    if n < 0 {
        return Some(Start::Offset(0));
    }
    Some(Start::Offset(if inclusive {
        n as u64
    } else {
        n as u64 + 1
    }))
}

impl EventHubs {
    pub(crate) fn new(host: &Host) -> Self {
        EventHubs {
            logs: LogEngine::new(host),
            crud: CrudEngine::new(host),
            appended: Notify::new(),
            next: AtomicU32::new(0),
        }
    }

    /// The partition count of an event hub created through ARM.
    fn declared(&self, sb: &SandboxId, hub: &str) -> Option<u64> {
        let suffix = format!("/eventhubs/{}", hub.to_ascii_lowercase());
        self.crud
            .list(sb, "eventhub", "")
            .into_iter()
            .find(|r| r.id.to_ascii_lowercase().ends_with(&suffix))
            .map(|r| {
                r.body["properties"]["partitionCount"]
                    .as_u64()
                    .unwrap_or(DEFAULT_PARTITIONS)
            })
    }

    /// Creates the hub's log on first use; returns its partition count.
    fn ensure(&self, sb: &SandboxId, hub: &str) -> usize {
        let k = key(hub);
        if !self.logs.exists(sb, &k) {
            let n = self
                .declared(sb, hub)
                .unwrap_or(DEFAULT_PARTITIONS)
                .clamp(1, 1024);
            let cfg = Config {
                retention: Some(RETENTION_SECS),
                ..Config::default()
            };
            let _ = self
                .logs
                .create(sb, &k, vec![serde_json::Value::Null; n as usize], cfg);
        }
        self.logs.partitions(sb, &k).map(|p| p.len()).unwrap_or(0)
    }

    pub(crate) async fn produce(&self, mut r: Receiver, addr: &str, st: &Conn) {
        let mut parts = addr.split('/');
        let hub = parts.next().unwrap_or("").to_string();
        let fixed: Option<u32> = match (parts.next(), parts.next()) {
            (Some(p), Some(n)) if p.eq_ignore_ascii_case("partitions") => n.parse().ok(),
            _ => None,
        };
        loop {
            let d = match r.recv::<Body<Value>>().await {
                Ok(d) => d,
                Err(e) => {
                    tracing::debug!(error = ?e, "event hub link closed");
                    break;
                }
            };
            let sb = st.sandbox();
            let n = self.ensure(&sb, &hub);
            let batch = *d.message_format() == Some(BATCH_FORMAT);
            let outer = d.message().clone();
            let messages: Vec<Message<Body<Value>>> = match (&outer.body, batch) {
                (Body::Data(items), true) => items
                    .iter()
                    .filter(|data| !crate::pad::too_deep(&data.0))
                    .filter_map(|data| {
                        serde_amqp::from_slice::<Deserializable<Message<Body<Value>>>>(&data.0)
                            .ok()
                            .map(|m| m.0)
                    })
                    .collect(),
                _ => vec![outer.clone()],
            };
            let outer_key = annotation(&outer, PARTITION_KEY).cloned();
            let mut ok = n > 0;
            for msg in messages {
                let pkey = annotation(&msg, PARTITION_KEY)
                    .cloned()
                    .or(outer_key.clone());
                let p = match (fixed, &pkey) {
                    (Some(p), _) => p,
                    (None, Some(Value::String(k))) => {
                        (k.bytes().fold(2_166_136_261u32, |h, b| {
                            (h ^ u32::from(b)).wrapping_mul(16_777_619)
                        })) % n as u32
                    }
                    _ => self.next.fetch_add(1, Ordering::Relaxed) % n.max(1) as u32,
                };
                let headers = msg
                    .application_properties
                    .as_ref()
                    .map(|ap| {
                        ap.0.iter()
                            .map(|(k, v)| (k.clone(), simple_to_bytes(v)))
                            .collect()
                    })
                    .unwrap_or_default();
                let raw = serde_amqp::to_vec(&Serializable(&msg)).unwrap_or_default();
                let rec = NewRecord {
                    key: match &pkey {
                        Some(Value::String(k)) => Some(k.clone().into_bytes()),
                        _ => None,
                    },
                    value: body_bytes(&msg.body),
                    headers,
                    time: None,
                    meta: json!({"amqp": B64.encode(raw)}),
                };
                if self.logs.append(&sb, &key(&hub), p, vec![rec]).is_err() {
                    ok = false;
                }
            }
            self.appended.notify_waiters();
            let _ = if ok {
                r.accept(&d).await
            } else {
                r.reject(&d, None).await
            };
        }
        let _ = r.close().await;
    }

    pub(crate) async fn consume(&self, mut s: Sender, addr: &str, st: &Conn) {
        let parts: Vec<&str> = addr.split('/').collect();
        let (hub, partition) = match parts.as_slice() {
            [hub, cg, _, pp, p]
                if cg.eq_ignore_ascii_case("consumergroups")
                    && pp.eq_ignore_ascii_case("partitions") =>
            {
                (hub.to_string(), p.parse::<u32>().ok())
            }
            _ => (parts.first().copied().unwrap_or("").to_string(), None),
        };
        let sb = st.sandbox();
        let n = self.ensure(&sb, &hub);
        let Some(p) = partition.filter(|p| (*p as usize) < n) else {
            let _ = s.close().await;
            return;
        };
        let k = key(&hub);
        let filter = s
            .source()
            .as_ref()
            .and_then(|src| src.filter.as_ref())
            .and_then(|f| {
                f.iter().find_map(|(_, v)| match v {
                    Value::Described(d) => match &d.value {
                        Value::String(s) => Some(s.clone()),
                        _ => None,
                    },
                    Value::String(s) => Some(s.clone()),
                    _ => None,
                })
            });
        let part = self
            .logs
            .partitions(&sb, &k)
            .ok()
            .and_then(|ps| ps.get(p as usize).cloned());
        let (start, next) = part.map_or((0, 0), |x| (x.start, x.next));
        let mut offset = match filter.as_deref().and_then(parse_filter) {
            Some(Start::Offset(o)) => o.max(start).min(next),
            Some(Start::Latest) => next,
            Some(Start::Time(ms)) => {
                let at = OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
                    .unwrap_or(OffsetDateTime::UNIX_EPOCH);
                self.logs.offset_at(&sb, &k, p, at).unwrap_or(next)
            }
            None => start,
        };
        loop {
            let notified = self.appended.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let batch = match self.logs.read(&sb, &k, p, offset, 100) {
                Ok(b) => b,
                Err(mcle_engine_log::LogError::OffsetOutOfRange { start, .. }) => {
                    offset = start;
                    continue;
                }
                Err(_) => break,
            };
            if batch.records.is_empty() {
                tokio::select! {
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                    _ = s.on_detach() => break,
                }
                continue;
            }
            for rec in batch.records {
                offset = rec.offset + 1;
                let sendable = Sendable::builder()
                    .message(outgoing(&rec))
                    .settled(true)
                    .build();
                // Event Hubs consumers never settle; waiting for an outcome would stall the link.
                if s.send_batchable(sendable).await.is_err() {
                    let _ = s.close().await;
                    return;
                }
            }
        }
        let _ = s.close().await;
    }

    /// The `$management` node's READ operations for event hubs and partitions.
    pub(crate) fn management(
        &self,
        sb: &SandboxId,
        op: Option<&str>,
        ty: Option<&str>,
        name: Option<&str>,
        partition: Option<&str>,
    ) -> Result<Value, (i32, String)> {
        if op != Some("READ") {
            return Err((501, format!("operation {op:?} is not supported")));
        }
        let hub = name.ok_or((400, "missing name".to_string()))?;
        let n = self.ensure(sb, hub);
        let k = key(hub);
        let parts = self.logs.partitions(sb, &k).unwrap_or_default();
        match ty {
            Some("com.microsoft:eventhub") => Ok(map(vec![
                ("name", Value::String(hub.to_string())),
                (
                    "created_at",
                    Value::Timestamp(Timestamp::from_milliseconds(0)),
                ),
                ("partition_count", Value::Int(n as i32)),
                (
                    "partition_ids",
                    Value::Array(Array::from(
                        (0..n)
                            .map(|i| Value::String(i.to_string()))
                            .collect::<Vec<_>>(),
                    )),
                ),
            ])),
            Some("com.microsoft:partition") => {
                let id = partition.ok_or((400, "missing partition".to_string()))?;
                let part = id
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| parts.get(i))
                    .ok_or((404, format!("partition {id} not found")))?;
                let last = (part.next > part.start)
                    .then(|| {
                        self.logs
                            .read(sb, &k, id.parse().unwrap_or(0), part.next - 1, 1)
                            .ok()
                            .and_then(|b| b.records.into_iter().next())
                    })
                    .flatten();
                Ok(map(vec![
                    ("name", Value::String(hub.to_string())),
                    ("partition", Value::String(id.to_string())),
                    ("begin_sequence_number", Value::Long(part.start as i64)),
                    (
                        "last_enqueued_sequence_number",
                        Value::Long(part.next as i64 - 1),
                    ),
                    (
                        "last_enqueued_offset",
                        Value::String((part.next as i64 - 1).to_string()),
                    ),
                    (
                        "last_enqueued_time_utc",
                        Value::Timestamp(Timestamp::from_milliseconds(
                            last.map_or(0, |r| millis(r.time)),
                        )),
                    ),
                    ("is_partition_empty", Value::Bool(part.next == part.start)),
                ]))
            }
            other => Err((501, format!("type {other:?} is not supported"))),
        }
    }
}

/// The message an Event Hubs consumer receives for a stored record.
fn outgoing(rec: &Record) -> Message<Body<Value>> {
    let stored = rec
        .meta
        .get("amqp")
        .and_then(|v| v.as_str())
        .and_then(|s| B64.decode(s).ok())
        .and_then(|raw| {
            serde_amqp::from_slice::<Deserializable<Message<Body<Value>>>>(&raw)
                .ok()
                .map(|m| m.0)
        });
    let mut msg = stored.unwrap_or_else(|| {
        let mut ap = ApplicationProperties::default();
        for (k, v) in &rec.headers {
            let value = match String::from_utf8(v.clone()) {
                Ok(s) => SimpleValue::String(s),
                Err(_) => SimpleValue::Binary(Binary::from(v.clone())),
            };
            ap.0.insert(k.clone(), value);
        }
        Message::builder()
            .application_properties(ap)
            .body(Body::Data(
                vec![Data(Binary::from(rec.value.clone()))].into(),
            ))
            .build()
    });
    let mut ann = msg.message_annotations.take().unwrap_or_default();
    let mut put = |k: &str, v: Value| {
        ann.0.insert(OwnedKey::Symbol(Symbol::from(k)), v);
    };
    put("x-opt-sequence-number", Value::Long(rec.offset as i64));
    put("x-opt-offset", Value::String(rec.offset.to_string()));
    put(
        "x-opt-enqueued-time",
        Value::Timestamp(Timestamp::from_milliseconds(millis(rec.time))),
    );
    if let Some(k) = &rec.key {
        put(
            PARTITION_KEY,
            Value::String(String::from_utf8_lossy(k).to_string()),
        );
    }
    msg.message_annotations = Some(MessageAnnotations(ann.0));
    msg
}
