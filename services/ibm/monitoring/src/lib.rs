#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
pub mod promql;
pub mod remote;

use mcle_engine_telemetry::{MetricId, Sample, Telemetry, SCOPE};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use promql::{Labels, Matcher, Val};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_BODY: usize = 32 << 20;
const MAX_POINTS: i64 = 11_000;

/// IBM Cloud Monitoring's Prometheus endpoints: remote write and the HTTP query API.
pub struct Monitoring {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Monitoring {
        telemetry: Telemetry::new(host),
    })
}

fn namespace(ctx: &RequestContext) -> String {
    let account = match &ctx.scope {
        Scope::Ibm { account, .. } => account.as_str(),
        _ => "",
    };
    format!("{account}{SCOPE}prometheus")
}

fn bad(msg: impl std::fmt::Display) -> OpOutput {
    OpOutput::json_status(
        400,
        json!({"status": "error", "errorType": "bad_data", "error": msg.to_string()}),
    )
}

fn ok(data: Value) -> OpOutput {
    OpOutput::json(json!({"status": "success", "data": data}))
}

/// RFC 3339 or Unix seconds → milliseconds.
fn time_ms(s: &str) -> Option<i64> {
    if let Ok(f) = s.parse::<f64>() {
        return f.is_finite().then_some((f * 1000.0).round() as i64);
    }
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn step_ms(s: &str) -> Option<i64> {
    match s.parse::<f64>() {
        Ok(f) if f > 0.0 => Some((f * 1000.0).round() as i64),
        Ok(_) => None,
        Err(_) => promql::duration_ms(s),
    }
}

fn num(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf" } else { "-Inf" }.into()
    } else {
        v.to_string()
    }
}

fn point(t: i64, v: f64) -> Value {
    json!([t as f64 / 1000.0, num(v)])
}

/// Parameters from the query string and, for POST, the form body; repeated keys are kept.
fn params(input: &OpInput) -> Vec<(String, String)> {
    let mut p = input.query.clone();
    if input
        .header("content-type")
        .is_some_and(|c| c.starts_with("application/x-www-form-urlencoded"))
    {
        p.extend(mcle_sdk::util::parse_query(&String::from_utf8_lossy(
            &input.raw,
        )));
    }
    p
}

fn get<'a>(p: &'a [(String, String)], k: &str) -> Option<&'a str> {
    p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

struct Store<'a> {
    telemetry: &'a Telemetry,
    sb: &'a SandboxId,
    ns: String,
}

fn labels(id: &MetricId) -> Labels {
    let mut l = id.dims.clone();
    l.insert("__name__".into(), id.name.clone());
    l
}

impl Store<'_> {
    fn ids(&self, ms: &[Matcher]) -> Vec<MetricId> {
        self.telemetry
            .metrics(self.sb, &|id| {
                id.namespace == self.ns && ms.iter().all(|m| m.matches(&labels(id)))
            })
            .into_iter()
            .map(|m| m.id)
            .collect()
    }
}

impl promql::Source for Store<'_> {
    fn select(&self, ms: &[Matcher], start: i64, end: i64) -> Vec<(Labels, Vec<(i64, f64)>)> {
        self.ids(ms)
            .into_iter()
            .filter_map(|id| {
                let pts: Vec<(i64, f64)> = self
                    .telemetry
                    .buckets(self.sb, &id, start + 1, end + 1, 1)
                    .into_iter()
                    .filter_map(|b| b.stat("avg").map(|v| (b.start_ms, v)))
                    .collect();
                (!pts.is_empty()).then(|| (labels(&id), pts))
            })
            .collect()
    }
}

fn instant_json(v: Val, t: i64) -> Value {
    match v {
        Val::Scalar(s) => json!({"resultType": "scalar", "result": point(t, s)}),
        Val::Vector(v) => json!({
            "resultType": "vector",
            "result": v.into_iter()
                .map(|(l, x)| json!({"metric": l, "value": point(t, x)}))
                .collect::<Vec<_>>(),
        }),
        Val::Matrix(m) => json!({
            "resultType": "matrix",
            "result": m.into_iter()
                .map(|(l, pts)| json!({
                    "metric": l,
                    "values": pts.into_iter().map(|(t, v)| point(t, v)).collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
        }),
    }
}

impl Monitoring {
    fn store<'a>(&'a self, ctx: &'a RequestContext) -> Store<'a> {
        Store {
            telemetry: &self.telemetry,
            sb: &ctx.sandbox,
            ns: namespace(ctx),
        }
    }

    fn remote_write(&self, ctx: &RequestContext, raw: &[u8]) -> Result<OpOutput, CloudError> {
        let plain = remote::snappy(raw, MAX_BODY).map_err(CloudError::invalid)?;
        let series = remote::write_request(&plain).map_err(CloudError::invalid)?;
        let ns = namespace(ctx);
        for mut s in series {
            let Some(name) = s.labels.remove("__name__").filter(|n| !n.is_empty()) else {
                return Err(CloudError::invalid("series without a metric name"));
            };
            let id = MetricId {
                namespace: ns.clone(),
                name,
                dims: s.labels,
            };
            let samples = s
                .samples
                .into_iter()
                .map(|(t, v)| Sample::value(t, v))
                .collect();
            self.telemetry
                .put_metric(&ctx.sandbox, &id, None, samples)?;
        }
        Ok(OpOutput::empty(204))
    }

    fn query(&self, ctx: &RequestContext, p: &[(String, String)]) -> OpOutput {
        let Some(q) = get(p, "query") else {
            return bad("invalid parameter \"query\": query is required");
        };
        let t = match get(p, "time") {
            None => self.telemetry.now_ms(),
            Some(s) => match time_ms(s) {
                Some(t) => t,
                None => return bad(format!("invalid parameter \"time\": cannot parse {s:?}")),
            },
        };
        let expr = match promql::parse(q) {
            Ok(e) => e,
            Err(e) => return bad(format!("invalid parameter \"query\": {e}")),
        };
        match promql::eval(&expr, &self.store(ctx), t) {
            Ok(v) => ok(instant_json(v, t)),
            Err(e) => bad(e),
        }
    }

    fn query_range(&self, ctx: &RequestContext, p: &[(String, String)]) -> OpOutput {
        let Some(q) = get(p, "query") else {
            return bad("invalid parameter \"query\": query is required");
        };
        let field = |k: &str, f: fn(&str) -> Option<i64>| {
            get(p, k)
                .and_then(f)
                .ok_or_else(|| format!("invalid parameter \"{k}\""))
        };
        let (start, end, step) = match (
            field("start", time_ms),
            field("end", time_ms),
            field("step", step_ms),
        ) {
            (Ok(s), Ok(e), Ok(st)) => (s, e, st),
            (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => return bad(e),
        };
        if end < start {
            return bad("end timestamp must not be before start time");
        }
        if (end - start) / step > MAX_POINTS {
            return bad("exceeded maximum resolution of 11,000 points per timeseries. Try decreasing the query resolution (?step=XX)");
        }
        let expr = match promql::parse(q) {
            Ok(e) => e,
            Err(e) => return bad(format!("invalid parameter \"query\": {e}")),
        };
        let store = self.store(ctx);
        let mut series: BTreeMap<Labels, Vec<(i64, f64)>> = BTreeMap::new();
        let mut t = start;
        while t <= end {
            let v = match promql::eval(&expr, &store, t) {
                Ok(Val::Scalar(s)) => vec![(Labels::new(), s)],
                Ok(Val::Vector(v)) => v,
                Ok(Val::Matrix(_)) => {
                    return bad("invalid expression type \"range vector\" for range query, must be Scalar or instant Vector")
                }
                Err(e) => return bad(e),
            };
            for (l, x) in v {
                series.entry(l).or_default().push((t, x));
            }
            t += step;
        }
        ok(json!({
            "resultType": "matrix",
            "result": series.into_iter()
                .map(|(l, pts)| json!({
                    "metric": l,
                    "values": pts.into_iter().map(|(t, v)| point(t, v)).collect::<Vec<_>>(),
                }))
                .collect::<Vec<_>>(),
        }))
    }

    /// Series matching any `match[]` selector, or every series when there is none.
    fn matching(
        &self,
        ctx: &RequestContext,
        p: &[(String, String)],
    ) -> Result<Vec<Labels>, OpOutput> {
        let store = self.store(ctx);
        let selectors: Vec<&str> = p
            .iter()
            .filter(|(k, _)| k == "match[]")
            .map(|(_, v)| v.as_str())
            .collect();
        if selectors.is_empty() {
            return Ok(store.ids(&[]).iter().map(labels).collect());
        }
        let mut out: Vec<Labels> = vec![];
        for s in selectors {
            let ms = match promql::parse(s) {
                Ok(promql::Expr::Select(ms, None)) => ms,
                Ok(_) => {
                    return Err(bad(format!(
                        "invalid parameter \"match[]\": {s:?} is not a series selector"
                    )))
                }
                Err(e) => return Err(bad(format!("invalid parameter \"match[]\": {e}"))),
            };
            for id in store.ids(&ms) {
                let l = labels(&id);
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
        Ok(out)
    }

    fn labels(&self, ctx: &RequestContext, p: &[(String, String)], name: Option<&str>) -> OpOutput {
        let series = match self.matching(ctx, p) {
            Ok(s) => s,
            Err(e) => return e,
        };
        let mut out: Vec<String> = series
            .into_iter()
            .flat_map(|l| match name {
                Some(n) => l.get(n).cloned().into_iter().collect::<Vec<_>>(),
                None => l.into_keys().collect(),
            })
            .collect();
        out.sort();
        out.dedup();
        ok(json!(out))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Monitoring {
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
        let p = params(&input);
        Ok(match meta.name {
            "RemoteWrite" => return self.remote_write(ctx, &input.raw),
            "QueryGet" | "QueryPost" => self.query(ctx, &p),
            "QueryRangeGet" | "QueryRangePost" => self.query_range(ctx, &p),
            "Labels" => self.labels(ctx, &p, None),
            "LabelValues" => self.labels(ctx, &p, input.param("name")),
            "Series" => match self.matching(ctx, &p) {
                Ok(s) => ok(json!(s)),
                Err(e) => e,
            },
            other => return Err(CloudError::not_implemented("monitoring", other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_and_numbers() {
        assert_eq!(time_ms("1700000000.5"), Some(1_700_000_000_500));
        assert_eq!(time_ms("2026-01-01T00:00:00Z"), Some(1_767_225_600_000));
        assert_eq!(step_ms("15s"), Some(15_000));
        assert_eq!(step_ms("30"), Some(30_000));
        assert_eq!(step_ms("0"), None);
        assert_eq!(num(60.0), "60");
        assert_eq!(num(f64::INFINITY), "+Inf");
    }
}
