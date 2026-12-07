#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
pub mod query;

use mcle_engine_telemetry::{Range, Telemetry, SCOPE};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_LIMIT: usize = 1000;

/// Searches the entries that Logging Ingestion stores.
pub struct LoggingSearch {
    telemetry: Telemetry,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(LoggingSearch {
        telemetry: Telemetry::new(host),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("InvalidParameter")
}

fn time_ms(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

/// Whether log group `group` (`compartment/logGroup<SCOPE>log`) is in a search scope
/// (`compartment`, `compartment/logGroup` or `compartment/logGroup/log`).
fn in_scope(group: &str, scope: &str) -> bool {
    let Some((head, log)) = group.split_once(SCOPE) else {
        return false;
    };
    let full = format!("{head}/{log}");
    full == scope || full.starts_with(&format!("{scope}/"))
}

impl LoggingSearch {
    fn search(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let start = b["timeStart"]
            .as_str()
            .and_then(time_ms)
            .ok_or_else(|| invalid("timeStart is required."))?;
        let end = b["timeEnd"]
            .as_str()
            .and_then(time_ms)
            .ok_or_else(|| invalid("timeEnd is required."))?;
        if end < start {
            return Err(invalid("timeEnd must not be before timeStart."));
        }
        let q = query::parse(b["searchQuery"].as_str().unwrap_or_default())
            .map_err(|m| invalid(format!("Invalid search query: {m}")))?;
        let limit = input
            .query("limit")
            .and_then(|l| l.parse::<usize>().ok())
            .unwrap_or(100)
            .clamp(1, MAX_LIMIT);
        let at: usize = match input.query("page") {
            None | Some("") => 0,
            Some(p) => p.parse().map_err(|_| invalid("Invalid page token."))?,
        };
        let range = Range {
            start_ms: Some(start),
            end_ms: Some(end + 1),
        };
        let want = |g: &str, _: &str| q.sources.iter().any(|s| in_scope(g, s));
        let mut hits: Vec<(i64, Value)> = self
            .telemetry
            .search(&ctx.sandbox, &want, range, &|e| q.matches(&e.fields))
            .into_iter()
            .map(|(_, _, e)| (e.time_ms, e.fields))
            .collect();
        q.sort(&mut hits);
        let total = q.limit.map_or(hits.len(), |n| n.min(hits.len()));
        hits.truncate(total);
        let page: Vec<Value> = hits
            .iter()
            .skip(at)
            .take(limit)
            .map(|(t, c)| json!({"data": {"datetime": t, "logContent": c}}))
            .collect();
        let mut out = json!({
            "results": page,
            "summary": {"resultCount": page.len(), "fieldCount": 2},
        });
        if b["isReturnFieldInfo"] == true {
            out["fields"] = json!([
                {"fieldName": "datetime", "fieldType": "NUMBER"},
                {"fieldName": "logContent", "fieldType": "STRING"},
            ]);
        }
        let mut resp = OpOutput::json(out);
        if at + limit < total {
            resp = resp.with_header("opc-next-page", (at + limit).to_string());
        }
        Ok(resp)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for LoggingSearch {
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
        match meta.name {
            "SearchLogs" => self.search(ctx, &input),
            other => Err(CloudError::not_implemented("loggingsearch", other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes() {
        let g = format!("c1/lg1{SCOPE}log1");
        assert!(in_scope(&g, "c1"));
        assert!(in_scope(&g, "c1/lg1"));
        assert!(in_scope(&g, "c1/lg1/log1"));
        assert!(!in_scope(&g, "c1/lg"));
        assert!(!in_scope(&g, "c2"));
    }
}
