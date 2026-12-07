#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::monitor;
use mcle_engine_telemetry::Telemetry;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// Application Insights telemetry envelopes, stored as rows of the workspace-based tables
/// (`AppRequests`, `AppDependencies`, `AppTraces`, `AppExceptions`, `AppEvents`, `AppMetrics`,
/// `AppPageViews`, `AppAvailabilityResults`).
pub struct AppInsightsData {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AppInsightsData {
        telemetry: Telemetry::new(host),
    })
}

/// `[d.]hh:mm:ss[.fffffff]` → milliseconds.
fn duration_ms(s: &str) -> Option<f64> {
    let (days, rest) = match s.split_once('.') {
        Some((d, r)) if r.contains(':') && !d.contains(':') => (d.parse::<f64>().ok()?, r),
        _ => (0.0, s),
    };
    let p: Vec<&str> = rest.split(':').collect();
    let [h, m, sec] = p.as_slice() else {
        return None;
    };
    let secs = days * 86400.0
        + h.parse::<f64>().ok()? * 3600.0
        + m.parse::<f64>().ok()? * 60.0
        + sec.parse::<f64>().ok()?;
    Some((secs * 1000.0 * 1000.0).round() / 1000.0)
}

fn severity(v: &Value) -> Value {
    match v.as_str() {
        Some("Verbose") => json!(0),
        Some("Information") => json!(1),
        Some("Warning") => json!(2),
        Some("Error") => json!(3),
        Some("Critical") => json!(4),
        Some(n) => n.parse::<i64>().map_or(Value::Null, Value::from),
        None if v.is_i64() => v.clone(),
        None => Value::Null,
    }
}

fn success(v: &Value) -> Value {
    match v {
        Value::Bool(b) => json!(b),
        Value::String(s) => json!(s.eq_ignore_ascii_case("true")),
        _ => Value::Null,
    }
}

type Row = (&'static str, Map<String, Value>);

/// The rows an envelope becomes, with their table, or why it was rejected.
fn rows(env: &Value) -> Result<Vec<Row>, String> {
    let ikey = env["iKey"].as_str().unwrap_or_default();
    if uuid::Uuid::parse_str(ikey).is_err() {
        return Err(format!("Invalid instrumentation key '{ikey}'."));
    }
    let time = env["time"]
        .as_str()
        .ok_or("Field 'time' on type 'Envelope' is required.")?;
    if monitor::parse_time(time).is_none() {
        return Err(format!("Field 'time' has an invalid value '{time}'."));
    }
    let data = &env["data"]["baseData"];
    let kind = env["data"]["baseType"]
        .as_str()
        .ok_or("Field 'baseType' on type 'Data' is required.")?;
    let tags = &env["tags"];
    let mut common = Map::new();
    common.insert("TimeGenerated".into(), json!(time));
    for (col, tag) in [
        ("OperationId", "ai.operation.id"),
        ("ParentId", "ai.operation.parentId"),
        ("OperationName", "ai.operation.name"),
        ("AppRoleName", "ai.cloud.role"),
        ("AppRoleInstance", "ai.cloud.roleInstance"),
        ("UserId", "ai.user.id"),
        ("SessionId", "ai.session.id"),
        ("SDKVersion", "ai.internal.sdkVersion"),
    ] {
        if let Some(v) = tags[tag].as_str() {
            common.insert(col.into(), json!(v));
        }
    }
    let count = env["sampleRate"]
        .as_f64()
        .filter(|r| *r > 0.0)
        .map_or(1, |r| (100.0 / r).round() as i64);
    common.insert("ItemCount".into(), json!(count));
    if data["properties"].is_object() {
        common.insert("Properties".into(), data["properties"].clone());
    }
    if data["measurements"].is_object() {
        common.insert("Measurements".into(), data["measurements"].clone());
    }
    let dur = || {
        data["duration"]
            .as_str()
            .and_then(duration_ms)
            .map(Value::from)
    };
    let mut row = common.clone();
    let mut set = |k: &str, v: Option<Value>| {
        if let Some(v) = v.filter(|v| !v.is_null()) {
            row.insert(k.into(), v);
        }
    };
    let field = |k: &str| Some(data[k].clone());
    let table = match kind {
        "RequestData" => {
            set("Id", field("id"));
            set("Name", field("name"));
            set("Url", field("url"));
            set("Source", field("source"));
            set("Success", Some(success(&data["success"])));
            set("ResultCode", field("responseCode"));
            set("DurationMs", dur());
            "AppRequests"
        }
        "RemoteDependencyData" => {
            set("Id", field("id"));
            set("Name", field("name"));
            set("Target", field("target"));
            set("DependencyType", field("type"));
            set("Data", field("data"));
            set("Success", Some(success(&data["success"])));
            set("ResultCode", field("resultCode"));
            set("DurationMs", dur());
            "AppDependencies"
        }
        "MessageData" => {
            set("Message", field("message"));
            set("SeverityLevel", Some(severity(&data["severityLevel"])));
            "AppTraces"
        }
        "ExceptionData" => {
            let ex = data["exceptions"].as_array().cloned().unwrap_or_default();
            let outer = ex.first().cloned().unwrap_or(Value::Null);
            let inner = ex.last().cloned().unwrap_or(Value::Null);
            set("ExceptionType", Some(outer["typeName"].clone()));
            set("OuterType", Some(outer["typeName"].clone()));
            set("OuterMessage", Some(outer["message"].clone()));
            set("InnermostType", Some(inner["typeName"].clone()));
            set("InnermostMessage", Some(inner["message"].clone()));
            set(
                "ProblemId",
                Some(data["problemId"].clone())
                    .filter(|v| !v.is_null())
                    .or(Some(outer["typeName"].clone())),
            );
            set("SeverityLevel", Some(severity(&data["severityLevel"])));
            set("Details", Some(Value::Array(ex)));
            "AppExceptions"
        }
        "EventData" => {
            set("Name", field("name"));
            "AppEvents"
        }
        "PageViewData" => {
            set("Id", field("id"));
            set("Name", field("name"));
            set("Url", field("url"));
            set("DurationMs", dur());
            "AppPageViews"
        }
        "AvailabilityData" => {
            set("Id", field("id"));
            set("Name", field("name"));
            set("Location", field("runLocation"));
            set("Message", field("message"));
            set("Success", Some(success(&data["success"])));
            set("DurationMs", dur());
            "AppAvailabilityResults"
        }
        "MetricData" => {
            let metrics = data["metrics"]
                .as_array()
                .filter(|m| !m.is_empty())
                .ok_or("Field 'metrics' on type 'MetricsData' is required.")?;
            let mut out = vec![];
            for m in metrics {
                let mut r = common.clone();
                let name = m["name"].as_str().ok_or("Metric 'name' is required.")?;
                let value = m["value"].as_f64().ok_or("Metric 'value' is required.")?;
                r.insert("Name".into(), json!(name));
                if let Some(ns) = m["ns"].as_str() {
                    r.insert("Namespace".into(), json!(ns));
                }
                r.insert("Sum".into(), json!(value));
                r.insert("Min".into(), json!(m["min"].as_f64().unwrap_or(value)));
                r.insert("Max".into(), json!(m["max"].as_f64().unwrap_or(value)));
                r.insert("ItemCount".into(), json!(m["count"].as_i64().unwrap_or(1)));
                out.push(("AppMetrics", r));
            }
            return Ok(out);
        }
        other => return Err(format!("Unknown baseType '{other}'.")),
    };
    Ok(vec![(table, row)])
}

#[async_trait::async_trait]
impl ServiceFacade for AppInsightsData {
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
        if !matches!(meta.name, "Track" | "Track_V2") {
            return Err(CloudError::not_implemented("appinsightsdata", meta.name));
        }
        let envelopes = match &input.body {
            Value::Array(a) => a.clone(),
            v @ Value::Object(_) => vec![v.clone()],
            _ => {
                return Err(
                    CloudError::invalid("The request body must be a JSON array.")
                        .with_code("InvalidRequestContent"),
                )
            }
        };
        let (mut accepted, mut errors) = (0, vec![]);
        for (i, env) in envelopes.iter().enumerate() {
            match rows(env) {
                Ok(rows) => {
                    let ikey = env["iKey"].as_str().unwrap_or_default();
                    for (table, row) in rows {
                        monitor::append(&self.telemetry, &ctx.sandbox, table, ikey, vec![row])?;
                    }
                    accepted += 1;
                }
                Err(m) => errors.push(json!({"index": i, "statusCode": 400, "message": m})),
            }
        }
        let status = match (accepted, errors.len()) {
            (_, 0) => 200,
            (0, _) => 400,
            _ => 206,
        };
        Ok(OpOutput::json_status(
            status,
            json!({
                "itemsReceived": envelopes.len(),
                "itemsAccepted": accepted,
                "appId": null,
                "errors": errors,
            }),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn envelopes() {
        assert_eq!(duration_ms("00:00:01.5"), Some(1500.0));
        assert_eq!(duration_ms("1.00:00:00"), Some(86_400_000.0));
        let env = json!({
            "iKey": "00000000-0000-0000-0000-000000000001", "time": "2026-01-01T00:00:00Z",
            "tags": {"ai.operation.id": "op1", "ai.cloud.role": "web"},
            "data": {"baseType": "RequestData", "baseData": {
                "id": "r1", "name": "GET /", "duration": "00:00:00.250", "responseCode": "200",
                "success": true, "properties": {"k": "v"}}},
        });
        let r = rows(&env).unwrap();
        assert_eq!(r[0].0, "AppRequests");
        assert_eq!(r[0].1["DurationMs"], json!(250.0));
        assert_eq!(r[0].1["AppRoleName"], json!("web"));
        let mut bad = env.clone();
        bad["iKey"] = json!("nope");
        assert!(rows(&bad).is_err());
    }
}
