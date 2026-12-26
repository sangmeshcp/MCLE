//! OTLP/HTTP (JSON) export of everything the engine ingests, to a collector such as the
//! OpenTelemetry Collector, Grafana Alloy or Jaeger. Off unless [`install`] is called.

use crate::{Event, MetricId, Sample, Span};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::mpsc;

static EXPORTER: OnceLock<mpsc::Sender<(&'static str, Value)>> = OnceLock::new();

/// Exports to `endpoint` (`http://host:4318`); call inside a Tokio runtime. Later calls are
/// ignored.
pub fn install(endpoint: &str) -> Result<(), String> {
    let base = endpoint.trim_end_matches('/').to_string();
    if !base.starts_with("http://") {
        return Err(format!(
            "OTLP endpoint `{endpoint}`: only http:// endpoints are supported"
        ));
    }
    let (tx, mut rx) = mpsc::channel::<(&'static str, Value)>(1024);
    if EXPORTER.set(tx).is_err() {
        return Ok(());
    }
    tokio::spawn(async move {
        let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
        let mut warned = false;
        while let Some((path, body)) = rx.recv().await {
            let req = http::Request::post(format!("{base}{path}"))
                .header("content-type", "application/json")
                .body(Full::new(Bytes::from(body.to_string())));
            let Ok(req) = req else { continue };
            let sent = tokio::time::timeout(Duration::from_secs(10), client.request(req)).await;
            match sent {
                Ok(Ok(resp)) if resp.status().is_success() => {
                    let _ = resp.into_body().collect().await;
                }
                other => {
                    if !warned {
                        let why = match other {
                            Ok(Ok(r)) => format!("status {}", r.status()),
                            Ok(Err(e)) => e.to_string(),
                            Err(_) => "timed out".into(),
                        };
                        tracing::warn!(endpoint = %base, %why, "OTLP export failed; further failures are not logged");
                        warned = true;
                    }
                }
            }
        }
    });
    Ok(())
}

pub fn installed() -> bool {
    EXPORTER.get().is_some()
}

fn send(path: &'static str, body: Value) {
    if let Some(tx) = EXPORTER.get() {
        let _ = tx.try_send((path, body));
    }
}

fn value(v: &Value) -> Value {
    match v {
        Value::Bool(b) => json!({"boolValue": b}),
        Value::Number(n) if n.is_i64() => json!({"intValue": n.to_string()}),
        Value::Number(n) => json!({"doubleValue": n.as_f64()}),
        Value::String(s) => json!({"stringValue": s}),
        other => json!({"stringValue": other.to_string()}),
    }
}

fn attrs<'a>(pairs: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Vec<Value> {
    pairs
        .into_iter()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| json!({"key": k, "value": value(v)}))
        .collect()
}

/// `scope\u{1e}name` reports `name` as the service and the scope as `cloud.scope`.
fn resource(service: &str) -> Value {
    let (scope, name) = service.split_once(crate::SCOPE).unwrap_or(("", service));
    let mut a = vec![json!({"key": "service.name", "value": {"stringValue": name}})];
    if !scope.is_empty() {
        a.push(json!({"key": "cloud.scope", "value": {"stringValue": scope}}));
    }
    json!({ "attributes": a })
}

fn nanos(ms: i64) -> String {
    (i128::from(ms) * 1_000_000).to_string()
}

pub fn logs_body(group: &str, stream: &str, events: &[Event]) -> Value {
    let records: Vec<Value> = events
        .iter()
        .map(|e| {
            let mut a = vec![json!({"key": "log.stream", "value": {"stringValue": stream}})];
            let empty = Map::new();
            let fields = e.fields.as_object().unwrap_or(&empty);
            a.extend(attrs(
                fields
                    .iter()
                    .filter(|(k, _)| *k != "severity")
                    .map(|(k, v)| (k.as_str(), v)),
            ));
            let mut r = json!({
                "timeUnixNano": nanos(e.time_ms),
                "observedTimeUnixNano": nanos(e.ingested_ms),
                "body": {"stringValue": e.message},
                "attributes": a,
            });
            if let Some(s) = fields.get("severity").and_then(Value::as_str) {
                r["severityText"] = json!(s);
            }
            r
        })
        .collect();
    json!({"resourceLogs": [{
        "resource": resource(group),
        "scopeLogs": [{"scope": {"name": "mcle"}, "logRecords": records}],
    }]})
}

pub fn metric_body(id: &MetricId, unit: Option<&str>, samples: &[Sample]) -> Value {
    let dims: Vec<Value> = id
        .dims
        .iter()
        .map(|(k, v)| json!({"key": k, "value": {"stringValue": v}}))
        .collect();
    let single = samples
        .iter()
        .all(|s| s.count == 1.0 && s.values.len() == 1);
    let mut m = json!({"name": id.name, "unit": unit.unwrap_or("")});
    if single {
        m["gauge"] = json!({"dataPoints": samples.iter().map(|s| json!({
            "timeUnixNano": nanos(s.time_ms), "asDouble": s.sum, "attributes": dims,
        })).collect::<Vec<_>>()});
    } else {
        m["summary"] = json!({"dataPoints": samples.iter().map(|s| json!({
            "timeUnixNano": nanos(s.time_ms), "count": (s.count as u64).to_string(), "sum": s.sum,
            "quantileValues": [{"quantile": 0.0, "value": s.min}, {"quantile": 1.0, "value": s.max}],
            "attributes": dims,
        })).collect::<Vec<_>>()});
    }
    json!({"resourceMetrics": [{
        "resource": resource(&id.namespace),
        "scopeMetrics": [{"scope": {"name": "mcle"}, "metrics": [m]}],
    }]})
}

pub fn spans_body(spans: &[Span]) -> Value {
    let mut by: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    for s in spans {
        let kind = match s.kind.as_str() {
            "internal" => 1,
            "server" => 2,
            "client" => 3,
            "producer" => 4,
            "consumer" => 5,
            _ => 0,
        };
        let empty = Map::new();
        let mut v = json!({
            "traceId": s.trace_id, "spanId": s.span_id, "name": s.name, "kind": kind,
            "startTimeUnixNano": s.start_ns.to_string(), "endTimeUnixNano": s.end_ns.to_string(),
            "attributes": attrs(s.attributes.as_object().unwrap_or(&empty).iter().map(|(k, v)| (k.as_str(), v))),
            "status": {"code": if s.error { 2 } else { 0 }},
        });
        if let Some(p) = &s.parent_id {
            v["parentSpanId"] = json!(p);
        }
        by.entry(if s.service.is_empty() {
            "unknown"
        } else {
            &s.service
        })
        .or_default()
        .push(v);
    }
    json!({"resourceSpans": by.into_iter().map(|(svc, spans)| json!({
        "resource": resource(svc),
        "scopeSpans": [{"scope": {"name": "mcle"}, "spans": spans}],
    })).collect::<Vec<_>>()})
}

pub(crate) fn logs(group: &str, stream: &str, events: &[Event]) {
    if installed() && !events.is_empty() {
        send("/v1/logs", logs_body(group, stream, events));
    }
}

pub(crate) fn metric(id: &MetricId, unit: Option<&str>, samples: &[Sample]) {
    if installed() && !samples.is_empty() {
        send("/v1/metrics", metric_body(id, unit, samples));
    }
}

pub(crate) fn spans(spans: &[Span]) {
    if installed() && !spans.is_empty() {
        send("/v1/traces", spans_body(spans));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn bodies() {
        let ev = Event {
            seq: 0,
            time_ms: 1_700_000_000_000,
            ingested_ms: 1_700_000_000_001,
            message: "hello".into(),
            fields: json!({"severity": "ERROR", "code": 7}),
        };
        let b = logs_body("acct/us-east-1\u{1e}/aws/lambda/f", "s1", &[ev]);
        let r = &b["resourceLogs"][0];
        assert_eq!(
            r["resource"]["attributes"][0]["value"]["stringValue"],
            "/aws/lambda/f"
        );
        let rec = &r["scopeLogs"][0]["logRecords"][0];
        assert_eq!(rec["timeUnixNano"], "1700000000000000000");
        assert_eq!(rec["severityText"], "ERROR");
        assert_eq!(
            rec["attributes"][1],
            json!({"key": "code", "value": {"intValue": "7"}})
        );

        let id = MetricId {
            namespace: "App".into(),
            name: "Hits".into(),
            dims: [("Env".to_string(), "dev".to_string())].into(),
        };
        let g = metric_body(&id, Some("Count"), &[Sample::value(1, 2.0)]);
        let m = &g["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0];
        assert_eq!(m["gauge"]["dataPoints"][0]["asDouble"], 2.0);
        let s = metric_body(&id, None, &[Sample::set(1, 10.0, 4.0, 1.0, 5.0)]);
        let m = &s["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0];
        assert_eq!(m["summary"]["dataPoints"][0]["count"], "4");

        let span = Span {
            trace_id: "a".repeat(32),
            span_id: "b".repeat(16),
            parent_id: Some("c".repeat(16)),
            name: "GET /".into(),
            service: "api".into(),
            kind: "server".into(),
            start_ns: 1,
            end_ns: 2,
            attributes: json!({"http.status_code": 500}),
            error: true,
            meta: Value::Null,
        };
        let t = spans_body(&[span]);
        let sp = &t["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(
            (sp["kind"].clone(), sp["status"]["code"].clone()),
            (json!(2), json!(2))
        );
        assert_eq!(sp["parentSpanId"], "c".repeat(16));
    }

    #[tokio::test]
    async fn exports_to_collector() {
        use hyper::service::service_fn;
        let got: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sink = got.clone();
        tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let sink = sink.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req: http::Request<hyper::body::Incoming>| {
                        let sink = sink.clone();
                        async move {
                            let path = req.uri().path().to_string();
                            let body = req.into_body().collect().await.unwrap().to_bytes();
                            sink.lock()
                                .unwrap()
                                .push((path, serde_json::from_slice(&body).unwrap()));
                            Ok::<_, std::convert::Infallible>(http::Response::new(Full::new(
                                Bytes::new(),
                            )))
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(hyper_util::rt::TokioIo::new(sock), svc)
                        .await;
                });
            }
        });
        assert!(install("ftp://x").is_err());
        install(&format!("http://{addr}/")).unwrap();
        let ev = Event {
            seq: 0,
            time_ms: 1,
            ingested_ms: 1,
            message: "m".into(),
            fields: Value::Null,
        };
        logs("g", "s", &[ev]);
        // The exporter is shared, so what other tests write may arrive first.
        let arrived = || {
            got.lock().unwrap().iter().any(|(path, body)| {
                path == "/v1/logs"
                    && body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                        .as_array()
                        .is_some_and(|r| r.iter().any(|r| r["body"]["stringValue"] == "m"))
            })
        };
        for _ in 0..100 {
            if arrived() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the log did not arrive: {:?}", got.lock().unwrap());
    }
}
