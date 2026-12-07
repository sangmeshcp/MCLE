#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
pub mod kql;

use kql::Table;
use mcle_cloud_azure::monitor::{group, parse_time, table_of};
use mcle_engine_telemetry::{Range, Telemetry};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const MS: i64 = 1_000_000;

/// Log Analytics queries in KQL over the tables the ingestion services fill.
pub struct LogAnalyticsData {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(LogAnalyticsData {
        telemetry: Telemetry::new(host),
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("BadArgumentError")
}

/// `PT1H`, `P1DT2H30M`, `PT3600.0S`, `P2W` → milliseconds.
fn duration_ms(s: &str) -> Option<i64> {
    let rest = s.strip_prefix(['P', 'p'])?;
    let (mut total, mut num, mut time) = (0f64, String::new(), false);
    for c in rest.chars() {
        match c.to_ascii_uppercase() {
            'T' => time = true,
            d if d.is_ascii_digit() || d == '.' => num.push(d),
            u => {
                let n: f64 = num.parse().ok()?;
                num.clear();
                total += n * match (u, time) {
                    ('W', false) => 604_800_000.0,
                    ('D', false) => 86_400_000.0,
                    ('H', true) => 3_600_000.0,
                    ('M', true) => 60_000.0,
                    ('S', true) => 1000.0,
                    _ => return None,
                };
            }
        }
    }
    num.is_empty().then_some(total as i64)
}

/// The window of an ISO 8601 interval: `start/end`, `start/duration`, `duration/end` or a
/// duration ending now.
fn window(timespan: Option<&str>, now_ms: i64) -> Result<Range, CloudError> {
    let Some(ts) = timespan.filter(|t| !t.is_empty()) else {
        return Ok(Range::default());
    };
    let time = |s: &str| parse_time(s).map(|ns| ns / MS);
    let invalid = || bad(format!("Invalid timespan '{ts}'."));
    let (start, end) = match ts.split_once('/') {
        None => {
            let d = duration_ms(ts).ok_or_else(invalid)?;
            (now_ms - d, now_ms + 1)
        }
        Some((a, b)) => match (time(a), time(b), duration_ms(a), duration_ms(b)) {
            (Some(s), Some(e), ..) => (s, e),
            (Some(s), None, _, Some(d)) => (s, s + d),
            (None, Some(e), Some(d), _) => (e - d, e),
            _ => return Err(invalid()),
        },
    };
    Ok(Range {
        start_ms: Some(start),
        end_ms: Some(end),
    })
}

impl LogAnalyticsData {
    fn tables(&self, ctx: &RequestContext) -> Vec<String> {
        let mut t: Vec<String> = self
            .telemetry
            .groups(&ctx.sandbox)
            .iter()
            .filter_map(|g| table_of(g).map(str::to_string))
            .collect();
        t.sort();
        t.dedup();
        t
    }

    fn load(&self, ctx: &RequestContext, name: &str, range: Range) -> Option<Table> {
        let g = group(name);
        if !self.telemetry.groups(&ctx.sandbox).contains(&g) {
            return None;
        }
        let rows: Vec<Value> = self
            .telemetry
            .search(&ctx.sandbox, &|x, _| x == g, range, &|_| true)
            .into_iter()
            .map(|(_, _, e)| e.fields)
            .collect();
        Some(Table::from_rows(&rows))
    }

    fn query(
        &self,
        ctx: &RequestContext,
        query: Option<&str>,
        timespan: Option<&str>,
        prefer: &str,
    ) -> Result<Value, CloudError> {
        let src = query
            .filter(|q| !q.trim().is_empty())
            .ok_or_else(|| bad("The request had some invalid properties: query is required."))?;
        let now_ms = self.telemetry.now_ms();
        let range = window(timespan, now_ms)?;
        let q = kql::parse(src).map_err(|m| bad(format!("Syntax error: {m}")))?;
        let t = kql::run(&q, &|n| self.load(ctx, n, range), now_ms * MS)
            .map_err(|m| bad(format!("Semantic error: {m}")))?;
        let mut out = json!({"tables": [t.to_json("PrimaryResult")]});
        if prefer.contains("include-statistics=true") {
            out["statistics"] = json!({"query": {
                "executionTime": 0.0,
                "datasetStatistics": [{"tableRowCount": t.rows.len()}],
            }});
        }
        if prefer.contains("include-render=true") {
            out["render"] = json!({});
        }
        Ok(out)
    }

    fn metadata(&self, ctx: &RequestContext, workspace: &str) -> Value {
        let tables: Vec<Value> = self
            .tables(ctx)
            .into_iter()
            .map(|name| {
                let t = self.load(ctx, &name, Range::default()).unwrap_or_default();
                json!({
                    "id": format!("t/{name}"),
                    "name": name,
                    "columns": t.cols.iter()
                        .map(|(n, ty)| json!({"name": n, "type": ty.name()}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "tables": tables,
            "workspaces": [{"id": workspace, "resourceId": "", "name": workspace, "region": "local"}],
        })
    }

    fn batch(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let requests = body["requests"]
            .as_array()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| bad("The batch must contain at least one request."))?;
        let responses = requests
            .iter()
            .map(|r| {
                let id = r["id"].clone();
                let prefer = r["headers"]["Prefer"]
                    .as_str()
                    .or(r["headers"]["prefer"].as_str())
                    .unwrap_or_default();
                match self.query(
                    ctx,
                    r["body"]["query"].as_str(),
                    r["body"]["timespan"].as_str(),
                    prefer,
                ) {
                    Ok(b) => json!({"id": id, "status": 200, "body": b}),
                    Err(e) => json!({"id": id, "status": e.http_status, "body": {
                        "error": {"code": e.code, "message": e.message},
                    }}),
                }
            })
            .collect::<Vec<_>>();
        Ok(json!({ "responses": responses }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LogAnalyticsData {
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
        let prefer = input.header("prefer").unwrap_or_default().to_string();
        let out = match meta.name {
            "Query_Execute" | "Query_ExecuteWithResourceId" => self.query(
                ctx,
                input.body["query"].as_str(),
                input.body["timespan"].as_str(),
                &prefer,
            )?,
            "Query_Get" | "Query_GetWithResourceId" => {
                self.query(ctx, input.query("query"), input.query("timespan"), &prefer)?
            }
            "Query_Batch" => self.batch(ctx, &input.body)?,
            "Metadata_Get" | "Metadata_Post" => {
                self.metadata(ctx, input.param("workspaceId").unwrap_or_default())
            }
            other => return Err(CloudError::not_implemented("loganalyticsdata", other)),
        };
        Ok(OpOutput::json(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timespans() {
        assert_eq!(duration_ms("PT3600.0S"), Some(3_600_000));
        assert_eq!(duration_ms("P1DT2H30M"), Some(95_400_000));
        assert_eq!(duration_ms("1H"), None);
        let r = window(Some("2026-01-01T00:00:00Z/PT1M"), 0).ok();
        assert_eq!(r.and_then(|r| r.end_ms), Some(1_767_225_660_000));
        let r = window(Some("PT1M"), 120_000).ok();
        assert_eq!(r.and_then(|r| r.start_ms), Some(60_000));
        assert!(window(Some("yesterday"), 0).is_err());
    }
}
