use crate::pattern;
use crate::{error, parent, str_of, Logs, METRIC_FILTER};
use mcle_engine_telemetry::{LogError, MetricId, NewEvent, Range, Sample, SCOPE};
use mcle_sdk::{error::ErrorKind, CloudError, RequestContext};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Events older than this or this far in the future are rejected, as in AWS.
const TOO_OLD_MS: i64 = 14 * 86_400_000;
const TOO_NEW_MS: i64 = 2 * 3_600_000;
const MAX_LIMIT: usize = 10_000;

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "InvalidParameterException", msg)
}

fn no_stream() -> CloudError {
    error(
        ErrorKind::NotFound,
        "ResourceNotFoundException",
        "The specified log stream does not exist.",
    )
}

fn engine_err(e: LogError) -> CloudError {
    match e {
        LogError::NoSuchStream => no_stream(),
        LogError::Store(m) => CloudError::internal(m),
    }
}

fn int(b: &Value, k: &str) -> Option<i64> {
    b.get(k)
        .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

fn limit(b: &Value, default: usize) -> usize {
    int(b, "limit").map_or(default, |n| (n.max(1) as usize).min(MAX_LIMIT))
}

fn offset(token: Option<&str>) -> Result<usize, CloudError> {
    match token {
        None | Some("") => Ok(0),
        Some(t) => t
            .parse()
            .map_err(|_| invalid("The specified nextToken is invalid.")),
    }
}

/// The name in `logGroupName`, or in a `logGroupIdentifier` name or ARN.
fn group_of(b: &Value) -> String {
    if let Some(n) = b.get("logGroupName").and_then(Value::as_str) {
        return n.to_string();
    }
    let id = str_of(b, "logGroupIdentifier");
    match id.split_once(":log-group:") {
        Some((_, rest)) => rest.trim_end_matches(":*").to_string(),
        None => id.to_string(),
    }
}

impl Logs {
    pub(crate) fn scoped(ctx: &RequestContext, group: &str) -> String {
        format!("{}{SCOPE}{group}", parent(ctx))
    }

    fn stream_arn(ctx: &RequestContext, group: &str, stream: &str) -> String {
        let p = parent(ctx);
        let (account, region) = p.split_once('/').unwrap_or(("000000000000", "us-east-1"));
        format!("arn:aws:logs:{region}:{account}:log-group:{group}:log-stream:{stream}")
    }

    pub(crate) fn events(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if op == "TestMetricFilter" {
            let p = pattern::parse(str_of(b, "filterPattern")).map_err(invalid)?;
            let matches: Vec<Value> = b["logEventMessages"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(|(i, m)| {
                    let msg = m.as_str().unwrap_or_default();
                    pattern::matches(&p, msg).map(|x| {
                        let vals: BTreeMap<String, String> = x
                            .into_iter()
                            .map(|(k, v)| {
                                (k, v.as_str().map_or_else(|| v.to_string(), str::to_string))
                            })
                            .collect();
                        json!({"eventNumber": i + 1, "eventMessage": msg, "extractedValues": vals})
                    })
                })
                .collect();
            return Ok(json!({ "matches": matches }));
        }
        let group = group_of(b);
        self.require_group(ctx, &group)?;
        let key = Self::scoped(ctx, &group);
        let sb = &ctx.sandbox;
        let stream = str_of(b, "logStreamName");
        match op {
            "CreateLogStream" => {
                if !self
                    .telemetry
                    .create_stream(sb, &key, stream, Value::Null)?
                {
                    return Err(error(
                        ErrorKind::AlreadyExists,
                        "ResourceAlreadyExistsException",
                        "The specified log stream already exists",
                    ));
                }
                Ok(json!({}))
            }
            "DeleteLogStream" => {
                if !self.telemetry.delete_stream(sb, &key, stream) {
                    return Err(no_stream());
                }
                Ok(json!({}))
            }
            "DescribeLogStreams" => self.describe_streams(ctx, &group, b),
            "PutLogEvents" => self.put_events(ctx, &group, stream, b),
            "GetLogEvents" => {
                let range = Range {
                    start_ms: int(b, "startTime"),
                    end_ms: int(b, "endTime"),
                };
                let all = self
                    .telemetry
                    .read(sb, &key, stream, range)
                    .map_err(engine_err)?;
                let n = limit(b, MAX_LIMIT);
                let token = b.get("nextToken").and_then(Value::as_str);
                let head = b
                    .get("startFromHead")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (from, to) = match token.and_then(|t| t.split_once('/')) {
                    Some(("f", n0)) => {
                        let at = n0
                            .parse::<usize>()
                            .map_err(|_| invalid("The specified nextToken is invalid."))?
                            .min(all.len());
                        (at, (at + n).min(all.len()))
                    }
                    Some(("b", n0)) => {
                        let at = n0
                            .parse::<usize>()
                            .map_err(|_| invalid("The specified nextToken is invalid."))?
                            .min(all.len());
                        (at.saturating_sub(n), at)
                    }
                    Some(_) => return Err(invalid("The specified nextToken is invalid.")),
                    None if head => (0, n.min(all.len())),
                    None => (all.len().saturating_sub(n), all.len()),
                };
                let events: Vec<Value> = all[from..to]
                    .iter()
                    .map(|e| json!({"timestamp": e.time_ms, "message": e.message, "ingestionTime": e.ingested_ms}))
                    .collect();
                Ok(json!({
                    "events": events,
                    "nextForwardToken": format!("f/{to:056}"),
                    "nextBackwardToken": format!("b/{from:056}"),
                }))
            }
            "FilterLogEvents" => {
                let p = pattern::parse(str_of(b, "filterPattern")).map_err(invalid)?;
                let names: Vec<String> = b["logStreamNames"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let prefix = str_of(b, "logStreamNamePrefix");
                if !names.is_empty() && !prefix.is_empty() {
                    return Err(invalid(
                        "You cannot specify both LogStreamNames and LogStreamNamePrefix.",
                    ));
                }
                let range = Range {
                    start_ms: int(b, "startTime"),
                    end_ms: int(b, "endTime").map(|e| e + 1),
                };
                let want = |g: &str, s: &str| {
                    g == key
                        && (names.is_empty() || names.iter().any(|n| n == s))
                        && s.starts_with(prefix)
                };
                let hits = self.telemetry.search(sb, &want, range, &|e| {
                    pattern::matches(&p, &e.message).is_some()
                });
                let at = offset(b.get("nextToken").and_then(Value::as_str))?;
                let n = limit(b, MAX_LIMIT);
                let page: Vec<Value> = hits
                    .iter()
                    .skip(at)
                    .take(n)
                    .map(|(_, s, e)| {
                        json!({
                            "logStreamName": s, "timestamp": e.time_ms, "message": e.message,
                            "ingestionTime": e.ingested_ms, "eventId": format!("{:020}{:016}", e.time_ms, e.seq),
                        })
                    })
                    .collect();
                let searched: Vec<Value> = self
                    .telemetry
                    .streams(sb, &key)
                    .into_iter()
                    .filter(|s| want(&key, &s.name))
                    .map(|s| json!({"logStreamName": s.name, "searchedCompletely": true}))
                    .collect();
                let mut out = json!({"events": page, "searchedLogStreams": searched});
                if at + n < hits.len() {
                    out["nextToken"] = json!((at + n).to_string());
                }
                Ok(out)
            }
            other => Err(CloudError::not_implemented("logs", other)),
        }
    }

    fn describe_streams(
        &self,
        ctx: &RequestContext,
        group: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let prefix = str_of(b, "logStreamNamePrefix");
        let by_time = str_of(b, "orderBy") == "LastEventTime";
        if by_time && !prefix.is_empty() {
            return Err(invalid(
                "Cannot order by LastEventTime with a logStreamNamePrefix.",
            ));
        }
        let mut streams: Vec<_> = self
            .telemetry
            .streams(&ctx.sandbox, &Self::scoped(ctx, group))
            .into_iter()
            .filter(|s| s.name.starts_with(prefix))
            .collect();
        if by_time {
            streams.sort_by_key(|s| s.last_ms.unwrap_or_default());
        }
        if b.get("descending").and_then(Value::as_bool) == Some(true) {
            streams.reverse();
        }
        let at = offset(b.get("nextToken").and_then(Value::as_str))?;
        let n = limit(b, 50);
        let page: Vec<Value> = streams
            .iter()
            .skip(at)
            .take(n)
            .map(|s| {
                let mut v = json!({
                    "logStreamName": s.name, "creationTime": s.created_ms,
                    "arn": Self::stream_arn(ctx, group, &s.name), "storedBytes": s.bytes,
                });
                for (k, x) in [
                    ("firstEventTimestamp", s.first_ms),
                    ("lastEventTimestamp", s.last_ms),
                    ("lastIngestionTime", s.last_ingested_ms),
                ] {
                    if let Some(x) = x {
                        v[k] = json!(x);
                    }
                }
                v
            })
            .collect();
        let mut out = json!({ "logStreams": page });
        if at + n < streams.len() {
            out["nextToken"] = json!((at + n).to_string());
        }
        Ok(out)
    }

    fn put_events(
        &self,
        ctx: &RequestContext,
        group: &str,
        stream: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let given = b["logEvents"].as_array().cloned().unwrap_or_default();
        if given.is_empty() {
            return Err(invalid("1 validation error detected: Value at 'logEvents' failed to satisfy constraint: Member must have length greater than or equal to 1"));
        }
        let now = self.telemetry.now_ms();
        let mut prev = i64::MIN;
        let (mut too_old, mut too_new, mut events) = (None, None, Vec::new());
        for (i, e) in given.iter().enumerate() {
            let t = int(e, "timestamp").unwrap_or_default();
            if t < prev {
                return Err(invalid(
                    "Log events in a single PutLogEvents request must be in chronological order.",
                ));
            }
            prev = t;
            if t < now - TOO_OLD_MS {
                too_old = Some(i);
            } else if t > now + TOO_NEW_MS {
                too_new = too_new.or(Some(i));
            } else {
                events.push(NewEvent {
                    time_ms: t,
                    message: str_of(e, "message").to_string(),
                    fields: Value::Null,
                });
            }
        }
        let stored = self
            .telemetry
            .append(
                &ctx.sandbox,
                &Self::scoped(ctx, group),
                stream,
                events,
                false,
            )
            .map_err(engine_err)?;
        self.apply_metric_filters(ctx, group, &stored)?;
        let mut out = json!({ "nextSequenceToken": format!("{:056}", stored.last().map_or(0, |e| e.seq + 1)) });
        if too_old.is_some() || too_new.is_some() {
            let mut r = json!({});
            if let Some(i) = too_old {
                r["tooOldLogEventEndIndex"] = json!(i + 1);
            }
            if let Some(i) = too_new {
                r["tooNewLogEventStartIndex"] = json!(i);
            }
            out["rejectedLogEventsInfo"] = r;
        }
        Ok(out)
    }

    /// Turns matching events into metric values, as each metric filter of the group says.
    fn apply_metric_filters(
        &self,
        ctx: &RequestContext,
        group: &str,
        events: &[mcle_engine_telemetry::Event],
    ) -> Result<(), CloudError> {
        let filters: Vec<Value> = self
            .engine
            .list(&ctx.sandbox, METRIC_FILTER, &parent(ctx))
            .into_iter()
            .map(|r| r.body)
            .filter(|f| f["logGroupName"] == group)
            .collect();
        for f in filters {
            let Ok(p) = pattern::parse(str_of(&f, "filterPattern")) else {
                continue;
            };
            for t in f["metricTransformations"].as_array().into_iter().flatten() {
                let mut by: BTreeMap<MetricId, Vec<Sample>> = BTreeMap::new();
                for e in events {
                    let Some(x) = pattern::matches(&p, &e.message) else {
                        continue;
                    };
                    let field = |raw: &str| -> Option<String> {
                        if raw.starts_with('$') {
                            x.get(raw)
                                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                        } else {
                            Some(raw.to_string())
                        }
                    };
                    let Some(value) =
                        field(str_of(t, "metricValue")).and_then(|v| v.parse::<f64>().ok())
                    else {
                        continue;
                    };
                    let dims = t["dimensions"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, v)| {
                            field(v.as_str().unwrap_or_default()).map(|v| (k.clone(), v))
                        })
                        .collect();
                    let id = MetricId {
                        namespace: str_of(t, "metricNamespace").to_string(),
                        name: str_of(t, "metricName").to_string(),
                        dims,
                    };
                    by.entry(id)
                        .or_default()
                        .push(Sample::value(e.time_ms, value));
                }
                let unit = t.get("unit").and_then(Value::as_str);
                if by.is_empty() {
                    if let Some(d) = t.get("defaultValue").and_then(Value::as_f64) {
                        let id = MetricId {
                            namespace: str_of(t, "metricNamespace").to_string(),
                            name: str_of(t, "metricName").to_string(),
                            dims: BTreeMap::new(),
                        };
                        by.insert(id, vec![Sample::value(self.telemetry.now_ms(), d)]);
                    }
                }
                for (id, samples) in by {
                    self.telemetry.put_metric(
                        &ctx.sandbox,
                        &Self::metric_scope(ctx, id),
                        unit,
                        samples,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// CloudWatch metrics are per account and region; the namespace carries the scope.
    pub(crate) fn metric_scope(ctx: &RequestContext, mut id: MetricId) -> MetricId {
        id.namespace = format!("{}{SCOPE}{}", parent(ctx), id.namespace);
        id
    }
}
