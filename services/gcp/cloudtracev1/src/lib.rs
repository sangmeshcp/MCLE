#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::telemetry::{span_from_v1, span_project, span_to_v1};
use mcle_engine_telemetry::{Span, Telemetry};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

/// Cloud Trace v1: traces patched in and read back from the telemetry engine, including spans
/// written with v2 or OTLP-shaped data in the same project.
pub struct CloudTraceV1 {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CloudTraceV1 {
        telemetry: Telemetry::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
}

fn ns(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| t.unix_timestamp_nanos() as i64)
}

fn root(spans: &[Span]) -> Option<&Span> {
    spans.iter().find(|s| {
        s.parent_id
            .as_ref()
            .is_none_or(|p| !spans.iter().any(|x| &x.span_id == p))
    })
}

fn duration_ns(v: &str) -> Option<i64> {
    let (n, unit) = v
        .find(|c: char| c.is_ascii_alphabetic())
        .map_or((v, "ms"), |i| v.split_at(i));
    let n: f64 = n.parse().ok()?;
    Some(
        (n * match unit {
            "s" => 1e9,
            "ms" => 1e6,
            "us" => 1e3,
            _ => return None,
        }) as i64,
    )
}

/// The v1 list filter: `root:` and `span:` name prefixes (`+` for exact), `latency:` minimum
/// root duration, and `label:value` on any span.
fn keep(filter: &str, spans: &[Span]) -> Result<bool, CloudError> {
    for term in filter.split_whitespace() {
        let (exact, term) = term.strip_prefix('+').map_or((false, term), |t| (true, t));
        let (k, v) = term
            .split_once(':')
            .ok_or_else(|| invalid(format!("Invalid filter term {term}")))?;
        let name_ok = |n: &str| if exact { n == v } else { n.starts_with(v) };
        let ok = match k {
            "root" => root(spans).is_some_and(|r| name_ok(&r.name)),
            "span" => spans.iter().any(|s| name_ok(&s.name)),
            "latency" => {
                let min = duration_ns(v).ok_or_else(|| invalid(format!("Invalid latency {v}")))?;
                root(spans).is_some_and(|r| r.end_ns - r.start_ns >= min)
            }
            label => spans.iter().any(|s| {
                s.attributes[label]
                    .as_str()
                    .map_or_else(|| s.attributes[label].to_string(), str::to_string)
                    .starts_with(v)
            }),
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

fn trace_json(project: &str, id: &str, spans: &[Span], view: &str) -> Value {
    let spans: Vec<Value> = match view {
        "COMPLETE" => spans.iter().map(span_to_v1).collect(),
        "ROOTSPAN" => root(spans).map(span_to_v1).into_iter().collect(),
        _ => vec![],
    };
    let mut t = json!({"projectId": project, "traceId": id});
    if !spans.is_empty() {
        t["spans"] = json!(spans);
    }
    t
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CloudTraceV1 {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let project = input.param("projectId").unwrap_or_default().to_string();
        let mine = |spans: Vec<Span>| -> Vec<Span> {
            spans
                .into_iter()
                .filter(|s| span_project(s) == project)
                .collect()
        };
        let out = match meta.name {
            "projects.patchTraces" => {
                let mut spans = vec![];
                for t in input.body["traces"].as_array().into_iter().flatten() {
                    let id = t["traceId"].as_str().unwrap_or_default();
                    for s in t["spans"].as_array().into_iter().flatten() {
                        spans.push(span_from_v1(&project, id, s).map_err(invalid)?);
                    }
                }
                self.telemetry.put_spans(&ctx.sandbox, spans)?;
                json!({})
            }
            "projects.traces.get" => {
                let id = input.param("traceId").unwrap_or_default().to_lowercase();
                let spans = mine(self.telemetry.trace(&ctx.sandbox, &id));
                if spans.is_empty() {
                    return Err(CloudError::new(
                        ErrorKind::NotFound,
                        format!("Trace {id} not found."),
                    ));
                }
                trace_json(&project, &id, &spans, "COMPLETE")
            }
            "projects.traces.list" => {
                let view = match input.query("view") {
                    Some("2" | "ROOTSPAN") => "ROOTSPAN",
                    Some("3" | "COMPLETE") => "COMPLETE",
                    _ => "MINIMAL",
                };
                let start = input.query("startTime").and_then(ns).unwrap_or(i64::MIN);
                let end = input.query("endTime").and_then(ns).unwrap_or(i64::MAX);
                let filter = input.query("filter").unwrap_or_default();
                let mut traces = vec![];
                for (id, spans) in self.telemetry.traces(&ctx.sandbox, i64::MIN, i64::MAX) {
                    let spans = mine(spans);
                    // A trace is in the window when its root span ends inside it.
                    let Some(r) = root(&spans) else { continue };
                    if r.end_ns < start || r.end_ns > end || !keep(filter, &spans)? {
                        continue;
                    }
                    traces.push((id, spans));
                }
                let order = input.query("orderBy").unwrap_or("start");
                let (field, desc) = order
                    .split_once(' ')
                    .map_or((order, false), |(f, d)| (f, d == "desc"));
                match field {
                    "trace_id" => traces.sort_by(|a, b| a.0.cmp(&b.0)),
                    "name" => traces.sort_by_key(|t| root(&t.1).map(|r| r.name.clone())),
                    "duration" => traces.sort_by_key(|t| root(&t.1).map(|r| r.end_ns - r.start_ns)),
                    "start" => traces.sort_by_key(|t| root(&t.1).map(|r| r.start_ns)),
                    other => return Err(invalid(format!("Invalid orderBy field {other}"))),
                }
                if desc {
                    traces.reverse();
                }
                let size = input
                    .query("pageSize")
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .unwrap_or(1000);
                let at = match input.query("pageToken") {
                    Some(t) if !t.is_empty() => {
                        t.parse().map_err(|_| invalid("Invalid page token."))?
                    }
                    _ => 0usize,
                };
                let page: Vec<Value> = traces
                    .iter()
                    .skip(at)
                    .take(size)
                    .map(|(id, s)| trace_json(&project, id, s, view))
                    .collect();
                let mut out = json!({ "traces": page });
                if at + size < traces.len() {
                    out["nextPageToken"] = json!((at + size).to_string());
                }
                out
            }
            other => return Err(CloudError::not_implemented("cloudtrace", other)),
        };
        Ok(OpOutput::json(out))
    }
}
