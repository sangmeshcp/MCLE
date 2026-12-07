//! How Cloud Logging and Cloud Monitoring name time series in the telemetry engine, so
//! log-based metrics written by one are read by the other.

use mcle_engine_telemetry::{MetricId, Span, SCOPE};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

pub fn namespace(project: &str) -> String {
    format!("projects/{project}{SCOPE}monitoring")
}

/// A series: the metric type, its labels, and the monitored resource's type and labels.
pub fn series_id(project: &str, metric: &Value, resource: &Value) -> MetricId {
    let mut dims = BTreeMap::new();
    let labels = |v: &Value| v["labels"].as_object().cloned().unwrap_or_default();
    for (k, v) in labels(metric) {
        dims.insert(
            format!("metric.{k}"),
            v.as_str().map_or_else(|| v.to_string(), str::to_string),
        );
    }
    for (k, v) in labels(resource) {
        dims.insert(
            format!("resource.{k}"),
            v.as_str().map_or_else(|| v.to_string(), str::to_string),
        );
    }
    dims.insert(
        "resource".into(),
        resource["type"].as_str().unwrap_or("global").to_string(),
    );
    MetricId {
        namespace: namespace(project),
        name: metric["type"].as_str().unwrap_or_default().to_string(),
        dims,
    }
}

/// The `metric` and `resource` objects of a series.
pub fn series_parts(id: &MetricId) -> (Value, Value) {
    let (mut m, mut r) = (Map::new(), Map::new());
    for (k, v) in &id.dims {
        if let Some(k) = k.strip_prefix("metric.") {
            m.insert(k.to_string(), json!(v));
        } else if let Some(k) = k.strip_prefix("resource.") {
            r.insert(k.to_string(), json!(v));
        }
    }
    let rtype = id
        .dims
        .get("resource")
        .cloned()
        .unwrap_or_else(|| "global".into());
    (
        json!({"type": id.name, "labels": m}),
        json!({"type": rtype, "labels": r}),
    )
}

// ----- Cloud Trace spans (v2 and v1 shapes) in the telemetry engine

fn ns_of(v: &Value) -> i64 {
    v.as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .map_or(0, |t| t.unix_timestamp_nanos() as i64)
}

pub fn rfc3339_ns(ns: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ns))
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

/// The project a stored span belongs to.
pub fn span_project(s: &Span) -> &str {
    s.meta["project"].as_str().unwrap_or_default()
}

fn kind_v2(k: &str) -> &'static str {
    match k {
        "internal" => "INTERNAL",
        "server" => "SERVER",
        "client" => "CLIENT",
        "producer" => "PRODUCER",
        "consumer" => "CONSUMER",
        _ => "SPAN_KIND_UNSPECIFIED",
    }
}

/// A v2 `Span` written to `project`.
pub fn span_from_v2(project: &str, v: &Value) -> Result<Span, String> {
    let name = v["name"].as_str().unwrap_or_default();
    let rest = name
        .strip_prefix(&format!("projects/{project}/traces/"))
        .ok_or_else(|| format!("Invalid span name {name}"))?;
    let (trace, span) = rest
        .split_once("/spans/")
        .ok_or_else(|| format!("Invalid span name {name}"))?;
    let hex = |s: &str, n: usize| s.len() == n && s.chars().all(|c| c.is_ascii_hexdigit());
    if !hex(trace, 32) || !hex(span, 16) {
        return Err(format!("Invalid trace or span id in {name}"));
    }
    let mut attrs = Map::new();
    for (k, a) in v["attributes"]["attributeMap"]
        .as_object()
        .into_iter()
        .flatten()
    {
        let val = a["stringValue"]["value"]
            .as_str()
            .map(|s| json!(s))
            .or_else(|| {
                a["intValue"]
                    .as_str()
                    .and_then(|i| i.parse::<i64>().ok())
                    .map(|i| json!(i))
            })
            .or_else(|| a["intValue"].as_i64().map(|i| json!(i)))
            .or_else(|| a["boolValue"].as_bool().map(|b| json!(b)))
            .unwrap_or(Value::Null);
        attrs.insert(k.clone(), val);
    }
    // REST clients may send enums as numbers.
    let kind = match (v["spanKind"].as_str(), v["spanKind"].as_i64()) {
        (Some("INTERNAL"), _) | (_, Some(1)) => "internal",
        (Some("SERVER"), _) | (_, Some(2)) => "server",
        (Some("CLIENT"), _) | (_, Some(3)) => "client",
        (Some("PRODUCER"), _) | (_, Some(4)) => "producer",
        (Some("CONSUMER"), _) | (_, Some(5)) => "consumer",
        _ => "",
    };
    let service = attrs
        .get("g.co/gae/app/module")
        .or(attrs.get("service.name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok(Span {
        trace_id: trace.to_lowercase(),
        span_id: span.to_lowercase(),
        parent_id: v["parentSpanId"]
            .as_str()
            .filter(|p| !p.is_empty())
            .map(str::to_lowercase),
        name: v["displayName"]["value"]
            .as_str()
            .unwrap_or_default()
            .to_string(),
        service,
        kind: kind.to_string(),
        start_ns: ns_of(&v["startTime"]),
        end_ns: ns_of(&v["endTime"]),
        attributes: Value::Object(attrs),
        error: v["status"]["code"].as_i64().is_some_and(|c| c != 0),
        meta: json!({"project": project, "status": v.get("status"), "sameProcessAsParentSpan": v.get("sameProcessAsParentSpan")}),
    })
}

/// A v1 `TraceSpan` of `trace_id` written to `project`. v1 span ids are decimal.
pub fn span_from_v1(project: &str, trace_id: &str, v: &Value) -> Result<Span, String> {
    let id = |x: &Value| -> Option<String> {
        let n = x
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .or_else(|| x.as_u64())?;
        Some(format!("{n:016x}"))
    };
    if trace_id.len() != 32 || !trace_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Invalid trace id {trace_id}"));
    }
    let span_id = id(&v["spanId"]).ok_or("Each span needs a numeric spanId")?;
    let labels = v["labels"].as_object().cloned().unwrap_or_default();
    Ok(Span {
        trace_id: trace_id.to_lowercase(),
        span_id,
        parent_id: id(&v["parentSpanId"]).filter(|p| p != "0000000000000000"),
        name: v["name"].as_str().unwrap_or_default().to_string(),
        service: String::new(),
        kind: match (v["kind"].as_str(), v["kind"].as_i64()) {
            (Some("RPC_SERVER"), _) | (_, Some(1)) => "server",
            (Some("RPC_CLIENT"), _) | (_, Some(2)) => "client",
            _ => "",
        }
        .to_string(),
        start_ns: ns_of(&v["startTime"]),
        end_ns: ns_of(&v["endTime"]),
        attributes: Value::Object(labels),
        error: false,
        meta: json!({"project": project}),
    })
}

pub fn span_to_v1(s: &Span) -> Value {
    let dec = |h: &str| u64::from_str_radix(h, 16).unwrap_or_default().to_string();
    let labels: Map<String, Value> = s
        .attributes
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            (
                k.clone(),
                json!(v.as_str().map_or_else(|| v.to_string(), str::to_string)),
            )
        })
        .collect();
    let mut out = json!({
        "spanId": dec(&s.span_id), "name": s.name,
        "kind": match s.kind.as_str() { "server" => "RPC_SERVER", "client" => "RPC_CLIENT", _ => "SPAN_KIND_UNSPECIFIED" },
        "startTime": rfc3339_ns(s.start_ns), "endTime": rfc3339_ns(s.end_ns), "labels": labels,
    });
    if let Some(p) = &s.parent_id {
        out["parentSpanId"] = json!(dec(p));
    }
    out
}

pub fn span_to_v2(s: &Span) -> Value {
    let project = span_project(s);
    let attrs: Map<String, Value> = s
        .attributes
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| {
            let a = match v {
                Value::Bool(b) => json!({"boolValue": b}),
                Value::Number(n) if n.is_i64() => json!({"intValue": n.to_string()}),
                other => json!({"stringValue": {"value": other.as_str().map_or_else(|| other.to_string(), str::to_string)}}),
            };
            (k.clone(), a)
        })
        .collect();
    let mut out = json!({
        "name": format!("projects/{project}/traces/{}/spans/{}", s.trace_id, s.span_id),
        "spanId": s.span_id, "displayName": {"value": s.name},
        "startTime": rfc3339_ns(s.start_ns), "endTime": rfc3339_ns(s.end_ns),
        "attributes": {"attributeMap": attrs}, "spanKind": kind_v2(&s.kind),
    });
    if let Some(p) = &s.parent_id {
        out["parentSpanId"] = json!(p);
    }
    if let Some(st) = s.meta.get("status").filter(|v| !v.is_null()) {
        out["status"] = st.clone();
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let m = json!({"type": "custom.googleapis.com/x", "labels": {"env": "dev"}});
        let r = json!({"type": "gce_instance", "labels": {"zone": "a"}});
        let id = series_id("p", &m, &r);
        assert_eq!(series_parts(&id), (m, r));
    }

    #[test]
    fn spans_convert_between_versions() {
        let t = "0af7651916cd43dd8448eb211c80319c";
        let v2 = json!({
            "name": format!("projects/p/traces/{t}/spans/00f067aa0ba902b7"),
            "spanId": "00f067aa0ba902b7", "displayName": {"value": "GET /"},
            "startTime": "2026-01-01T00:00:00Z", "endTime": "2026-01-01T00:00:01.5Z",
            "spanKind": "SERVER", "status": {"code": 13},
            "attributes": {"attributeMap": {"http.status": {"intValue": "500"}}},
        });
        let s = span_from_v2("p", &v2).unwrap();
        assert!(s.error && s.end_ns - s.start_ns == 1_500_000_000);
        assert_eq!(
            span_to_v2(&s)["attributes"]["attributeMap"]["http.status"]["intValue"],
            "500"
        );
        let v1 = span_to_v1(&s);
        assert_eq!(
            v1["spanId"],
            u64::from_str_radix("00f067aa0ba902b7", 16)
                .unwrap()
                .to_string()
        );
        assert_eq!(span_from_v1("p", t, &v1).unwrap().span_id, s.span_id);
        assert!(span_from_v2("q", &v2).is_err());
    }
}
