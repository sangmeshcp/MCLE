//! `GET /_mcle/messages` and `/_mcle/invocations` over whatever the plugins can report.

use crate::internal::{json_resp, plain};
use crate::server::Gateway;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bytes::Bytes;
use http::{HeaderValue, Response};
use http_body_util::Full;
use mcle_sdk::inspect::{ContainerKind, InspectedInvocation, InspectedMessage, MessageState};
use mcle_sdk::SandboxId;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const DEFAULT_LIMIT: usize = 100;
/// Rows in one response, whatever the limit; `x-mcle-truncated` marks a cut.
const MAX_ROWS: usize = 1000;

struct Filter<'a> {
    cloud: Option<&'a str>,
    service: Option<&'a str>,
    name: Option<&'a str>,
    limit: usize,
}

impl<'a> Filter<'a> {
    fn parse(q: &'a [(String, String)]) -> Result<Self, String> {
        let mut f = Filter {
            cloud: None,
            service: None,
            name: None,
            limit: DEFAULT_LIMIT,
        };
        for (k, v) in q {
            match k.as_str() {
                "sandbox" => {}
                "cloud" => f.cloud = Some(v),
                "service" => f.service = Some(v),
                "name" => f.name = Some(v),
                "limit" => {
                    f.limit = v
                        .parse::<usize>()
                        .map_err(|_| format!("bad limit `{v}`"))?
                        .min(MAX_ROWS)
                }
                _ => return Err(format!("unknown filter `{k}`")),
            }
        }
        Ok(f)
    }

    fn source(&self, cloud: Option<&str>, service: &str) -> bool {
        self.cloud.is_none_or(|c| cloud == Some(c)) && self.service.is_none_or(|s| service == s)
    }
}

/// Text as it is, anything else as base64 with `<key>_encoding` saying so.
fn put_bytes(row: &mut Map<String, Value>, key: &str, data: &[u8]) {
    let (value, encoding) = match std::str::from_utf8(data) {
        Ok(s) => (s.to_string(), "utf-8"),
        Err(_) => (B64.encode(data), "base64"),
    };
    row.insert(key.into(), value.into());
    row.insert(format!("{key}_encoding"), encoding.into());
}

fn rfc3339(t: Option<OffsetDateTime>) -> Value {
    t.and_then(|t| t.format(&Rfc3339).ok())
        .map_or(Value::Null, Value::String)
}

fn message_row(row: &mut Map<String, Value>, m: InspectedMessage) {
    row.insert("id".into(), m.id.into());
    put_bytes(row, "body", &m.body);
    let attributes: BTreeMap<String, String> = m.attributes.into_iter().collect();
    row.insert("attributes".into(), json!(attributes));
    row.insert("time".into(), rfc3339(m.time));
    if let Some(key) = m.key {
        put_bytes(row, "key", &key);
    }
    if let Some(state) = m.state {
        let state = match state {
            MessageState::Visible => "visible",
            MessageState::InFlight => "in_flight",
            MessageState::Delayed => "delayed",
        };
        row.insert("state".into(), state.into());
    }
    for (key, value) in [
        ("receives", m.receives.map(u64::from)),
        ("partition", m.partition.map(u64::from)),
        ("offset", m.offset),
    ] {
        if let Some(value) = value {
            row.insert(key.into(), value.into());
        }
    }
}

fn respond(rows: Vec<Value>, truncated: bool) -> Response<Full<Bytes>> {
    let mut resp = json_resp(200, Value::Array(rows));
    if truncated {
        resp.headers_mut()
            .insert("x-mcle-truncated", HeaderValue::from_static("true"));
    }
    resp
}

pub(crate) fn messages(
    gw: &Gateway,
    sandbox: &SandboxId,
    q: &[(String, String)],
) -> Response<Full<Bytes>> {
    let filter = match Filter::parse(q) {
        Ok(f) => f,
        Err(e) => return plain(400, &e),
    };
    // Keyed so that a store two sources share is listed once.
    let mut found = BTreeMap::new();
    gw.each_inspector(|i| {
        for c in i.containers(sandbox) {
            let cloud = c.cloud.as_ref().map(|c| c.as_str().to_string());
            if !filter.source(cloud.as_deref(), &c.service)
                || filter.name.is_some_and(|n| n != c.name && n != c.id)
            {
                continue;
            }
            let key = (cloud, c.service.clone(), c.id.clone());
            found
                .entry(key)
                .or_insert_with(|| (c.kind, c.name, i.messages(sandbox, &c.id, filter.limit)));
        }
    });
    let mut rows = Vec::new();
    let mut truncated = false;
    for ((cloud, service, _), (kind, name, messages)) in found {
        for m in messages {
            if rows.len() == MAX_ROWS {
                truncated = true;
                break;
            }
            let mut row = Map::new();
            row.insert("cloud".into(), json!(cloud));
            row.insert("service".into(), json!(service));
            let kind = match kind {
                ContainerKind::Queue => "queue",
                ContainerKind::Stream => "stream",
            };
            row.insert("kind".into(), kind.into());
            row.insert("name".into(), json!(name));
            message_row(&mut row, m);
            rows.push(Value::Object(row));
        }
    }
    respond(rows, truncated)
}

fn invocation_row(name: String, i: InspectedInvocation) -> Map<String, Value> {
    let mut row = Map::new();
    row.insert("name".into(), name.into());
    row.insert("function".into(), i.function.into());
    row.insert("request_id".into(), i.request_id.into());
    row.insert("time".into(), rfc3339(i.time));
    put_bytes(&mut row, "payload", &i.payload);
    put_bytes(&mut row, "result", &i.result);
    row.insert("error".into(), json!(i.error));
    row.insert("logs".into(), i.logs.into());
    row.insert("duration_ms".into(), i.duration_ms.into());
    row.insert("truncated".into(), i.truncated.into());
    row
}

pub(crate) fn invocations(
    gw: &Gateway,
    sandbox: &SandboxId,
    q: &[(String, String)],
) -> Response<Full<Bytes>> {
    let filter = match Filter::parse(q) {
        Ok(f) => f,
        Err(e) => return plain(400, &e),
    };
    let mut rows: Vec<(Value, Map<String, Value>)> = Vec::new();
    for s in &gw.plugins.services {
        let m = s.manifest();
        let Some(inspector) = s.inspector() else {
            continue;
        };
        if !filter.source(Some(m.cloud.as_str()), m.name) {
            continue;
        }
        for (name, i) in inspector.invocations(sandbox) {
            if filter.name.is_some_and(|n| n != name && n != i.function) {
                continue;
            }
            let mut row = invocation_row(name, i);
            row.insert("cloud".into(), m.cloud.as_str().into());
            row.insert("service".into(), m.name.into());
            rows.push((row["time"].clone(), row));
        }
    }
    // RFC 3339 in UTC sorts as text; the sort is stable for equal times.
    rows.sort_by(|a, b| a.0.as_str().cmp(&b.0.as_str()));
    let keep = filter.limit.min(rows.len());
    let rows = rows.split_off(rows.len() - keep);
    respond(
        rows.into_iter().map(|(_, r)| Value::Object(r)).collect(),
        false,
    )
}

/// `GET` lists the captured mail of a sandbox; `DELETE` removes it.
pub(crate) fn mailbox(
    gw: &Gateway,
    sandbox: &SandboxId,
    q: &[(String, String)],
    clear: bool,
) -> Response<Full<Bytes>> {
    let mut limit = MAX_ROWS;
    let mut filters = Vec::new();
    let mut since = None;
    for (k, v) in q {
        match k.as_str() {
            "sandbox" => {}
            "channel" | "cloud" | "service" | "from" | "to" if !clear => {
                filters.push((k.as_str(), v.to_ascii_lowercase()))
            }
            "since" if !clear => match OffsetDateTime::parse(v, &Rfc3339) {
                Ok(t) => since = Some(t),
                Err(_) => return plain(400, &format!("bad since `{v}` (use RFC 3339)")),
            },
            "limit" if !clear => match v.parse::<usize>() {
                Ok(n) => limit = n.min(MAX_ROWS),
                Err(_) => return plain(400, &format!("bad limit `{v}`")),
            },
            _ => return plain(400, &format!("unknown filter `{k}`")),
        }
    }
    // Every mail facade reports the same store, so rows are keyed by message.
    let mut found = BTreeMap::new();
    gw.each_inspector(|i| {
        for row in i.mailbox(sandbox, clear) {
            let time = row["time"].as_str().unwrap_or_default();
            let time = OffsetDateTime::parse(time, &Rfc3339).unwrap_or(OffsetDateTime::UNIX_EPOCH);
            let id = row["id"].as_str().unwrap_or_default().to_string();
            found.insert((time, id), row);
        }
    });
    if clear {
        return json_resp(200, json!({"cleared": found.len()}));
    }
    let mut rows: Vec<Value> = found
        .into_iter()
        .filter(|((time, _), row)| {
            since.is_none_or(|s| *time >= s)
                && filters.iter().all(|(k, v)| matches_filter(row, k, v))
        })
        .map(|(_, row)| row)
        .collect();
    let cut = rows.len().saturating_sub(limit);
    let truncated = cut > 0 && limit == MAX_ROWS;
    respond(rows.split_off(cut), truncated)
}

/// `from` and `to` match any address containing the value; the others match exactly.
fn matches_filter(row: &Value, key: &str, value: &str) -> bool {
    let has = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.to_ascii_lowercase().contains(value))
    };
    match key {
        "from" => has(&row["from"]),
        "to" => ["to", "cc", "bcc"]
            .iter()
            .any(|k| row[*k].as_array().is_some_and(|a| a.iter().any(has))),
        _ => row[key]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(value)),
    }
}
