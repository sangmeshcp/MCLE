#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
pub mod query;

use mcle_engine_telemetry::{NewEvent, Range, Telemetry, SCOPE};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const DEFAULT_WINDOW_MS: i64 = 15 * 60 * 1000;
const MAX_LIMIT: usize = 50_000;

/// IBM Cloud Logs: the REST ingress (`/logs/v1/singles`) and the query API (Lucene or
/// DataPrime, streamed as server-sent events).
pub struct Logs {
    telemetry: Telemetry,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Logs {
        telemetry: Telemetry::new(host),
        host: host.clone(),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg)
}

fn account(ctx: &RequestContext) -> String {
    match &ctx.scope {
        Scope::Ibm { account, .. } => account.clone(),
        _ => String::new(),
    }
}

/// The account, and the instance when the endpoint's first label names one: each instance keeps
/// its own records.
fn owner(ctx: &RequestContext, input: &OpInput) -> String {
    let label = input
        .headers
        .iter()
        .find(|(k, _)| k == "host")
        .and_then(|(_, v)| v.split('.').next())
        .filter(|l| l.len() == 36 && l.matches('-').count() == 4);
    match label {
        Some(guid) => format!("{}/{guid}", account(ctx)),
        None => account(ctx),
    }
}

pub fn severity_name(n: i64) -> &'static str {
    match n {
        1 => "Debug",
        2 => "Verbose",
        4 => "Warning",
        5 => "Error",
        6 => "Critical",
        _ => "Info",
    }
}

fn iso(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

fn time_ms(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn pairs(v: &Value) -> Value {
    Value::Array(
        v.as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| json!({"key": k, "value": v.as_str().map_or_else(|| v.to_string(), str::to_string)}))
            .collect(),
    )
}

impl Logs {
    fn ingest(
        &self,
        ctx: &RequestContext,
        owner: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let items = body
            .as_array()
            .ok_or_else(|| invalid("The body must be a JSON array of log records."))?;
        let now = self.telemetry.now_ms();
        let mut groups: Vec<(String, String, Vec<NewEvent>)> = vec![];
        for (i, r) in items.iter().enumerate() {
            let app = r["applicationName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid(format!("Record {i} has no applicationName.")))?;
            let sub = r["subsystemName"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| invalid(format!("Record {i} has no subsystemName.")))?;
            let t = r["timestamp"].as_f64().map_or(now, |t| t as i64);
            let text = r["text"].clone();
            let user = match (&r["json"], &text) {
                (Value::Object(o), _) => Value::Object(o.clone()),
                (_, Value::Object(o)) => Value::Object(o.clone()),
                (_, Value::String(s)) => match serde_json::from_str::<Value>(s) {
                    Ok(v @ Value::Object(_)) => v,
                    _ => json!({ "text": s }),
                },
                _ => return Err(invalid(format!("Record {i} has no text."))),
            };
            let mut labels = Map::new();
            labels.insert("applicationname".into(), json!(app));
            labels.insert("subsystemname".into(), json!(sub));
            for (k, src) in [
                ("computername", "computerName"),
                ("category", "category"),
                ("classname", "className"),
                ("methodname", "methodName"),
                ("threadid", "threadId"),
            ] {
                if let Some(v) = r[src].as_str() {
                    labels.insert(k.into(), json!(v));
                }
            }
            let sev = r["severity"].as_i64().unwrap_or(3);
            let fields = json!({
                "metadata": {
                    "timestamp": iso(t),
                    "severity": severity_name(sev),
                    "logid": self.host.ids.uuid().to_string(),
                    "ingesttimestamp": iso(now),
                },
                "labels": labels,
                "userData": user,
            });
            let group = format!("{owner}{SCOPE}{app}");
            let ev = NewEvent {
                time_ms: t,
                message: user_text(&fields["userData"]),
                fields,
            };
            match groups.iter_mut().find(|(g, s, _)| *g == group && s == sub) {
                Some((_, _, v)) => v.push(ev),
                None => groups.push((group, sub.to_string(), vec![ev])),
            }
        }
        for (group, sub, events) in groups {
            self.telemetry
                .append(&ctx.sandbox, &group, &sub, events, true)
                .map_err(|e| CloudError::internal(format!("{e:?}")))?;
        }
        Ok(OpOutput::json(json!({})))
    }

    fn query(
        &self,
        ctx: &RequestContext,
        owner: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let src = body["query"]
            .as_str()
            .ok_or_else(|| invalid("query is required."))?;
        let meta = &body["metadata"];
        let syntax = meta["syntax"]
            .as_str()
            .unwrap_or("dataprime")
            .to_ascii_lowercase();
        let q = match syntax.as_str() {
            "lucene" | "query_syntax_lucene" => query::lucene(src),
            "dataprime" | "query_syntax_dataprime" => query::dataprime(src),
            other => return Err(invalid(format!("Unsupported syntax '{other}'."))),
        }
        .map_err(|m| invalid(format!("Invalid query: {m}")))?;
        let now = self.telemetry.now_ms();
        let end = meta["end_date"]
            .as_str()
            .and_then(time_ms)
            .unwrap_or(now + 1);
        let start = meta["start_date"]
            .as_str()
            .and_then(time_ms)
            .unwrap_or(end - DEFAULT_WINDOW_MS);
        let limit = meta["limit"]
            .as_u64()
            .map_or(2000, |l| (l as usize).min(MAX_LIMIT));
        let prefix = format!("{owner}{SCOPE}");
        let mut hits: Vec<Value> = self
            .telemetry
            .search(
                &ctx.sandbox,
                &|g, _| g.starts_with(&prefix),
                Range {
                    start_ms: Some(start),
                    end_ms: Some(end),
                },
                &|e| q.matches(&e.fields),
            )
            .into_iter()
            .map(|(_, _, e)| e.fields)
            .collect();
        q.order(&mut hits);
        hits.truncate(q.limit().unwrap_or(limit).min(limit));
        let results: Vec<Value> = hits
            .iter()
            .map(|r| {
                json!({
                    "metadata": pairs(&r["metadata"]),
                    "labels": pairs(&r["labels"]),
                    "user_data": r["userData"].to_string(),
                })
            })
            .collect();
        let id = self.host.ids.uuid().to_string();
        let mut sse = format!("data: {}\n\n", json!({"query_id": {"query_id": id}}));
        for chunk in results.chunks(1000) {
            sse.push_str(&format!(
                "data: {}\n\n",
                json!({"result": {"results": chunk}})
            ));
        }
        Ok(OpOutput {
            status: 200,
            headers: vec![],
            body: Body::Text {
                content_type: "text/event-stream".into(),
                data: sse,
            },
        })
    }
}

fn user_text(v: &Value) -> String {
    v["text"]
        .as_str()
        .map_or_else(|| v.to_string(), str::to_string)
}

#[async_trait::async_trait]
impl ServiceFacade for Logs {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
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
        let owner = owner(ctx, &input);
        match meta.name {
            "IngestSingles" => self.ingest(ctx, &owner, &input.body),
            "Query" => self.query(ctx, &owner, &input.body),
            other => Err(CloudError::not_implemented("logs", other)),
        }
    }
}
