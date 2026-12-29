//! Moving stream messages to a connector's target.

use crate::{gzip, ConnectorHub};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_engine_log::Record;
use mcle_engine_pubsub::relay;
use mcle_sdk::{CloudId, Principal, RequestContext, SandboxId, Scope};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{PoisonError, Weak};
use std::time::Duration;
use time::format_description::well_known::Rfc3339;

const TICK: Duration = Duration::from_millis(200);
const BATCH: usize = 100;
/// The largest message the Notifications target takes.
const MAX_NOTIFICATION: usize = 128 * 1024;

/// What it takes to move a connector's data: kept apart from the connector's record so that
/// the mover needs no request.
#[derive(Clone, Serialize, Deserialize)]
pub struct Route {
    pub active: bool,
    pub stream: String,
    /// The next offset of each partition of the stream.
    pub positions: BTreeMap<u32, u64>,
    pub target: Value,
    pub scope: Scope,
    pub base_url: String,
    pub batches: u64,
}

fn log_key(stream: &str) -> String {
    format!("ocistream/{stream}")
}

impl Route {
    fn context(&self, sb: &SandboxId) -> RequestContext {
        RequestContext {
            request_id: String::new(),
            sandbox: sb.clone(),
            cloud: CloudId::OCI,
            service: "connectorhub".into(),
            op: "MoveData".into(),
            principal: Principal::anonymous(),
            scope: self.scope.clone(),
            public_base_url: self.base_url.clone(),
            protocol: String::new(),
            api_version: None,
        }
    }
}

fn entry(stream: &str, r: &Record) -> Value {
    json!({
        "stream": stream,
        "partition": r.partition.to_string(),
        "key": r.key.as_ref().map(|k| B64.encode(k)),
        "value": B64.encode(&r.value),
        "offset": r.offset,
        "timestamp": r.time.format(&Rfc3339).unwrap_or_default(),
    })
}

impl ConnectorHub {
    /// The end of each partition of `stream`, for a cursor that reads what arrives from now.
    pub(crate) fn ends(&self, sb: &SandboxId, stream: &str) -> BTreeMap<u32, u64> {
        self.logs
            .partitions(sb, &log_key(stream))
            .map(|parts| {
                parts
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i as u32, p.next))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The next batch of an active route, with its positions moved past it.
    fn take(&self, sb: &SandboxId, id: &str) -> Option<(Route, Vec<Record>)> {
        let _guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let mut route = self.routes.get(sb, id).filter(|r| r.active)?;
        let key = log_key(&route.stream);
        let parts = self.logs.partitions(sb, &key).ok()?;
        let mut records = Vec::new();
        for (i, part) in parts.iter().enumerate() {
            let p = i as u32;
            let from = route
                .positions
                .get(&p)
                .copied()
                .unwrap_or(0)
                .clamp(part.start, part.next);
            let batch = self
                .logs
                .read(sb, &key, p, from, BATCH - records.len())
                .ok()?;
            route.positions.insert(p, batch.next);
            records.extend(batch.records);
            if records.len() >= BATCH {
                break;
            }
        }
        if records.is_empty() {
            return None;
        }
        route.batches += 1;
        self.routes.put(sb, id, &route).ok()?;
        Some((route, records))
    }

    fn deliver(&self, sb: &SandboxId, id: &str, route: &Route, records: &[Record]) {
        let ctx = route.context(sb);
        let send = |kind: &str, target: &str, input: Value| {
            relay::send(&self.host, &ctx, &ctx.scope, kind, target, input);
        };
        let text = |k: &str| route.target[k].as_str().unwrap_or_default();
        let entries = || records.iter().map(|r| entry(&route.stream, r));
        match text("kind") {
            "functions" => {
                let function = text("functionId");
                let body = Value::Array(entries().collect()).to_string();
                send(
                    "oci:functions:Invoke",
                    function,
                    json!({"functionId": function, "body": body}),
                );
            }
            "notifications" => {
                let topic = text("topicId");
                for r in records.iter().filter(|r| r.value.len() <= MAX_NOTIFICATION) {
                    let body = String::from_utf8_lossy(&r.value);
                    send(
                        "oci:ons:Publish",
                        topic,
                        json!({"topicId": topic, "body": body, "messageType": "JSON"}),
                    );
                }
            }
            "streaming" => {
                let messages: Vec<Value> = records
                    .iter()
                    .map(|r| {
                        json!({"key": r.key.as_ref().map(|k| B64.encode(k)),
                               "value": B64.encode(&r.value)})
                    })
                    .collect();
                send(
                    "oci:streaming:PutMessages",
                    text("streamId"),
                    json!({"streamId": text("streamId"), "messages": messages}),
                );
            }
            "objectStorage" => {
                let lines: String = entries().map(|e| format!("{e}\n")).collect();
                let now = self.host.clock.now().unix_timestamp();
                let prefix = text("objectNamePrefix").trim_end_matches('/');
                let prefix = match prefix {
                    "" => String::new(),
                    p => format!("{p}/"),
                };
                let name = format!("{prefix}{id}/{now}.{}.data.gz", route.batches);
                send(
                    "oci:objectstorage:PutObject",
                    text("bucketName"),
                    json!({"namespace": text("namespace"), "bucket": text("bucketName"),
                           "name": name, "data": B64.encode(gzip::encode(lines.as_bytes()))}),
                );
            }
            _ => {}
        }
    }

    /// Runs the sandbox's mover while it has an active route.
    pub(crate) fn start(&self, sb: &SandboxId) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if self.routes.list(sb, "").iter().any(|(_, r)| r.active) && running.insert(sb.0.clone()) {
            runtime.spawn(mover(self.me.clone(), sb.clone()));
        }
    }
}

async fn mover(me: Weak<ConnectorHub>, sb: SandboxId) {
    loop {
        tokio::time::sleep(TICK).await;
        let Some(hub) = me.upgrade() else { return };
        {
            let mut running = hub.running.lock().unwrap_or_else(PoisonError::into_inner);
            if !hub.routes.list(&sb, "").iter().any(|(_, r)| r.active) {
                running.remove(&sb.0);
                return;
            }
        }
        for (id, _) in hub
            .routes
            .list(&sb, "")
            .into_iter()
            .filter(|(_, r)| r.active)
        {
            if let Some((route, records)) = hub.take(&sb, &id) {
                hub.deliver(&sb, &id, &route, &records);
            }
        }
    }
}
