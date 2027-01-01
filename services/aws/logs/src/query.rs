//! StartQuery, GetQueryResults, StopQuery and DescribeQueries.

use crate::{error, insights, parent, str_of, Logs};
use mcle_engine_telemetry::{Range, SCOPE};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, RequestContext, Store};
use serde_json::{json, Value};

const QUERIES: &str = "logs-queries";
const MAX_LIMIT: i64 = 10_000;
const MAX_GROUPS: usize = 50;

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "InvalidParameterException", msg)
}

fn name_of(identifier: &str) -> &str {
    identifier
        .split_once(":log-group:")
        .map_or(identifier, |(_, rest)| rest.trim_end_matches(":*"))
}

impl Logs {
    fn queries(&self) -> Store<Value> {
        Store::new(self.host.state.clone(), QUERIES)
    }

    pub(crate) fn query_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "StartQuery" => self.start_query(ctx, b),
            "DescribeQueries" => self.describe_queries(ctx, b),
            _ => {
                let key = format!("{}/{}", parent(ctx), str_of(b, "queryId"));
                let q = self.queries().get(&ctx.sandbox, &key).ok_or_else(|| {
                    error(
                        ErrorKind::NotFound,
                        "ResourceNotFoundException",
                        "The specified query does not exist.",
                    )
                })?;
                if op == "StopQuery" {
                    return Err(invalid(
                        "The specified query is not running: it has already completed.",
                    ));
                }
                let all = q["results"].as_array().cloned().unwrap_or_default();
                let at = match str_of(b, "nextToken") {
                    "" => 0,
                    t => t
                        .parse::<usize>()
                        .map_err(|_| invalid("The specified nextToken is invalid."))?,
                };
                let size = b["maxItems"].as_i64().unwrap_or(MAX_LIMIT);
                if !(1..=MAX_LIMIT).contains(&size) {
                    return Err(invalid("maxItems must be between 1 and 10000."));
                }
                let size = size as usize;
                let page: Vec<Value> = all.iter().skip(at).take(size).cloned().collect();
                let mut out = json!({
                    "queryLanguage": "CWLI", "status": q["status"], "results": page,
                    "statistics": q["statistics"],
                });
                if at + size < all.len() {
                    out["nextToken"] = json!((at + size).to_string());
                }
                Ok(out)
            }
        }
    }

    fn start_query(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        if !matches!(str_of(b, "queryLanguage"), "" | "CWLI") {
            return Err(invalid(
                "MCLE runs only Logs Insights query language (CWLI).",
            ));
        }
        let list = |k: &str| -> Vec<String> {
            b[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .map(|v| name_of(v).to_string())
                .collect()
        };
        let mut groups = list("logGroupNames");
        let mut given = usize::from(!groups.is_empty());
        let identifiers = list("logGroupIdentifiers");
        given += usize::from(!identifiers.is_empty());
        groups.extend(identifiers);
        if let Some(n) = b["logGroupName"].as_str() {
            groups.push(n.to_string());
            given += 1;
        }
        if given != 1 || groups.len() > MAX_GROUPS {
            return Err(invalid(
                "Specify exactly one of logGroupName, logGroupNames or logGroupIdentifiers, with at most 50 log groups.",
            ));
        }
        let (Some(start), Some(end)) = (b["startTime"].as_i64(), b["endTime"].as_i64()) else {
            return Err(invalid("startTime and endTime are required."));
        };
        if start > end || start < 0 {
            return Err(invalid("End time should not be before the start time."));
        }
        let query = str_of(b, "queryString");
        let commands = insights::parse(query)
            .map_err(|m| error(ErrorKind::InvalidArgument, "MalformedQueryException", m))?;
        let limit = b["limit"].as_i64().unwrap_or(MAX_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("limit must be between 1 and 10000."));
        }
        for g in &groups {
            self.require_group(ctx, g)?;
        }
        let account = parent(ctx);
        let account = account.split('/').next().unwrap_or_default();
        let range = Range {
            start_ms: Some(start.saturating_mul(1000)),
            end_ms: Some(end.saturating_add(1).saturating_mul(1000)),
        };
        let keys: Vec<(String, &String)> =
            groups.iter().map(|g| (Self::scoped(ctx, g), g)).collect();
        let want = |g: &str, _: &str| keys.iter().any(|(k, _)| k == g);
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        for (group, stream, e) in self.telemetry.search(&ctx.sandbox, &want, range, &|_| true) {
            let name = group.split_once(SCOPE).map_or(group.as_str(), |x| x.1);
            let mut row = insights::Row::new();
            bytes += e.message.len();
            row.insert("@timestamp".into(), json!(e.time_ms));
            row.insert("@ingestionTime".into(), json!(e.ingested_ms));
            row.insert("@message".into(), json!(e.message));
            row.insert("@logStream".into(), json!(stream));
            row.insert("@log".into(), json!(format!("{account}:{name}")));
            row.insert(
                "@ptr".into(),
                json!(format!("{:020}{:016}", e.time_ms, e.seq)),
            );
            insights::discover(&mut row, &e.message);
            rows.push(row);
        }
        let scanned = rows.len();
        let outcome = insights::run(&commands, rows, limit as usize);
        let results: Vec<Value> = outcome
            .rows
            .iter()
            .map(|r| {
                json!(r
                    .iter()
                    .map(|(f, v)| json!({"field": f, "value": v}))
                    .collect::<Vec<_>>())
            })
            .collect();
        let id = self.host.ids.uuid().to_string();
        let mut record = json!({
            "queryId": id, "queryString": query, "status": "Complete",
            "createTime": self.host.clock.now().unix_timestamp() * 1000,
            "queryLanguage": "CWLI", "results": results, "_groups": groups,
            "statistics": {
                "recordsMatched": outcome.matched, "recordsScanned": scanned,
                "bytesScanned": bytes, "logGroupsScanned": groups.len(),
            },
        });
        if groups.len() == 1 {
            record["logGroupName"] = json!(groups[0]);
        }
        self.queries()
            .put(&ctx.sandbox, &format!("{}/{id}", parent(ctx)), &record)
            .map_err(|e| CloudError::internal(e.to_string()))?;
        Ok(json!({ "queryId": id }))
    }

    fn describe_queries(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let group = b["logGroupName"].as_str();
        let status = b["status"].as_str();
        let mut all: Vec<Value> = self
            .queries()
            .list(&ctx.sandbox, &format!("{}/", parent(ctx)))
            .into_iter()
            .map(|(_, q)| q)
            .filter(|q| status.is_none_or(|s| q["status"] == s))
            .filter(|q| {
                group.is_none_or(|g| {
                    q["_groups"]
                        .as_array()
                        .is_some_and(|l| l.iter().any(|x| x == g))
                })
            })
            .collect();
        all.sort_by_key(|q| std::cmp::Reverse(q["createTime"].as_i64()));
        let at = match str_of(b, "nextToken") {
            "" => 0,
            t => t
                .parse::<usize>()
                .map_err(|_| invalid("The specified nextToken is invalid."))?,
        };
        let size = b["maxResults"].as_i64().unwrap_or(1000).clamp(1, 1000) as usize;
        let page: Vec<Value> = all
            .iter()
            .skip(at)
            .take(size)
            .map(|q| {
                let mut out = json!({});
                for k in [
                    "queryId",
                    "queryString",
                    "status",
                    "createTime",
                    "logGroupName",
                    "queryLanguage",
                ] {
                    if !q[k].is_null() {
                        out[k] = q[k].clone();
                    }
                }
                out
            })
            .collect();
        let mut out = json!({ "queries": page });
        if at + size < all.len() {
            out["nextToken"] = json!((at + size).to_string());
        }
        Ok(out)
    }
}
