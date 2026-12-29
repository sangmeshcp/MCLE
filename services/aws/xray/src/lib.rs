#![forbid(unsafe_code)]
//! AWS X-Ray. Segments become spans in the telemetry engine, which exports them over OTLP when
//! an endpoint is configured; trace summaries and service graphs are computed from the stored
//! documents when asked for.

#[path = "../gen/mod.rs"]
pub mod gen;

mod filter;
mod trace;

use mcle_engine_telemetry::{Span, Telemetry};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use trace::TraceView;

/// Largest segment document X-Ray accepts.
const MAX_DOCUMENT: usize = 64 * 1024;
const MAX_SEGMENTS: usize = 500;
const MAX_TRACE_IDS: usize = 5;
const MAX_RULES: usize = 25;
const MAX_GROUPS: usize = 25;
const MAX_TAGS: usize = 50;
const PAGE: usize = 100;
/// How often a sampling client is told to report, and how long its quota lasts.
const INTERVAL_S: i64 = 10;
const QUOTA_TTL_S: i64 = 300;

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

fn not_found(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn prefix(ctx: &RequestContext) -> String {
    let (a, r) = location(ctx);
    format!("{a}/{r}/")
}

fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// `1-<8 hex>-<24 hex>` as the 32 hex digits OpenTelemetry uses.
fn otel_trace_id(id: &str) -> Option<String> {
    let mut p = id.split('-');
    let (v, time, rest) = (p.next()?, p.next()?, p.next()?);
    (v == "1" && hex(time, 8) && hex(rest, 24) && p.next().is_none())
        .then(|| format!("{time}{rest}").to_ascii_lowercase())
}

fn xray_trace_id(otel: &str) -> String {
    let (a, b) = otel.split_at(8.min(otel.len()));
    format!("1-{a}-{b}")
}

fn attributes(doc: &Value) -> Value {
    let mut a = Map::new();
    for (name, side, member) in [
        ("http.method", "request", "method"),
        ("http.url", "request", "url"),
        ("http.status_code", "response", "status"),
    ] {
        if let Some(v) = doc["http"][side].get(member) {
            a.insert(name.into(), v.clone());
        }
    }
    for (k, v) in doc["annotations"].as_object().into_iter().flatten() {
        a.insert(k.clone(), v.clone());
    }
    Value::Object(a)
}

struct Segment {
    trace: String,
    doc: Value,
}

/// The document's mistake, as `(code, message)`.
fn segment(raw: &str) -> Result<Segment, (String, &'static str, String)> {
    let fail = |id: &str, code: &'static str, why: &str| (id.to_string(), code, why.to_string());
    if raw.len() > MAX_DOCUMENT {
        return Err(fail(
            "",
            "MessageTooLong",
            "The segment document is larger than 64 KB.",
        ));
    }
    let doc: Value = serde_json::from_str(raw)
        .map_err(|_| fail("", "ParseError", "The segment document is not JSON."))?;
    let id = text(&doc, "id").to_string();
    if !hex(&id, 16) {
        return Err(fail(&id, "InvalidId", "id must be 16 hexadecimal digits."));
    }
    if otel_trace_id(text(&doc, "trace_id")).is_none() {
        return Err(fail(&id, "InvalidTraceId", "trace_id is not valid."));
    }
    if text(&doc, "name").is_empty() {
        return Err(fail(&id, "MissingName", "name is required."));
    }
    if doc["type"] == "subsegment" && !hex(text(&doc, "parent_id"), 16) {
        return Err(fail(
            &id,
            "MissingParentId",
            "A subsegment needs parent_id.",
        ));
    }
    let Some(start) = doc["start_time"].as_f64() else {
        return Err(fail(&id, "MissingStartTime", "start_time is required."));
    };
    match doc["end_time"].as_f64() {
        Some(end) if end >= start => {}
        None if doc["in_progress"] == true => {}
        _ => {
            return Err(fail(
                &id,
                "InvalidEndTime",
                "end_time is required, and cannot precede start_time, unless in_progress is true.",
            ))
        }
    }
    Ok(Segment {
        trace: text(&doc, "trace_id").to_string(),
        doc,
    })
}

/// Spans for a document and everything nested in it. Only the outermost carries the document.
fn spans(seg: &Segment, scope: &str) -> Vec<Span> {
    let trace = otel_trace_id(&seg.trace).unwrap_or_default();
    let service = text(&seg.doc, "name").to_string();
    let mut out = Vec::new();
    let mut queue = vec![(
        &seg.doc,
        seg.doc["parent_id"].as_str().map(str::to_string),
        true,
    )];
    while let Some((d, parent, top)) = queue.pop() {
        let id = text(d, "id").to_ascii_lowercase();
        if !hex(&id, 16) {
            continue;
        }
        let start = d["start_time"].as_f64().unwrap_or_default();
        let end = d["end_time"].as_f64().unwrap_or(start);
        let subsegment = !top || d["type"] == "subsegment";
        let kind = match (subsegment, d["namespace"].as_str()) {
            (false, _) => "server",
            (true, Some("aws" | "remote")) => "client",
            _ => "internal",
        };
        let mut meta = json!({"xray": {"scope": scope}});
        if top {
            meta["xray"]["document"] = d.clone();
        }
        out.push(Span {
            trace_id: trace.clone(),
            span_id: id.clone(),
            parent_id: parent,
            name: text(d, "name").to_string(),
            service: service.clone(),
            kind: kind.into(),
            start_ns: (start * 1e9) as i64,
            end_ns: (end * 1e9) as i64,
            attributes: attributes(d),
            error: d["error"] == true || d["fault"] == true || d["throttle"] == true,
            meta,
        });
        for c in d["subsegments"].as_array().into_iter().flatten() {
            queue.push((c, Some(id.clone()), false));
        }
    }
    out
}

fn view(scope: &str, trace: &str, spans: &[Span]) -> Option<TraceView> {
    let docs: Vec<Value> = spans
        .iter()
        .filter(|s| s.meta["xray"]["scope"] == scope)
        .filter_map(|s| s.meta["xray"].get("document").cloned())
        .collect();
    (!docs.is_empty()).then(|| TraceView::new(xray_trace_id(trace), docs))
}

fn expression(text: &str) -> Result<Option<filter::Expr>, CloudError> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    filter::parse(text).map(Some).ok_or_else(|| {
        invalid(format!(
            "MCLE does not support the filter expression `{text}`: use ok, error, fault, \
             throttle, partial, responsetime, duration, http.*, user, annotation.*, service() \
             and edge(), joined with AND, OR, NOT and parentheses."
        ))
    })
}

fn matches(e: &Option<filter::Expr>, t: &TraceView) -> bool {
    e.as_ref()
        .is_none_or(|e| e.holds(t, &t.nodes.iter().collect::<Vec<_>>()))
}

fn tags_of(list: &Value, into: &mut BTreeMap<String, String>) -> Result<(), CloudError> {
    for t in list.as_array().into_iter().flatten() {
        let key = text(t, "Key");
        if key.is_empty() || key.len() > 128 || text(t, "Value").len() > 256 {
            return Err(invalid(
                "A tag needs a key of 1 to 128 characters and a value of at most 256.",
            ));
        }
        if key.starts_with("aws:") {
            return Err(invalid("Tag keys cannot start with aws:."));
        }
        into.insert(key.into(), text(t, "Value").into());
    }
    if into.len() > MAX_TAGS {
        return Err(
            CloudError::invalid(format!("A resource can have {MAX_TAGS} tags."))
                .with_code("TooManyTagsException"),
        );
    }
    Ok(())
}

fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match input.body["NextToken"].as_str() {
        None | Some("") => 0,
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| invalid("NextToken is not valid."))?,
    };
    let end = items.len().min(start.saturating_add(PAGE));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

struct XRay {
    host: Host,
    telemetry: Telemetry,
    /// Sampling rules by name, with their tags and times.
    rules: Store<Value>,
    groups: Store<Value>,
    config: Store<Value>,
    /// Serializes read-modify-write of rules and groups.
    changes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(XRay {
        host: host.clone(),
        telemetry: Telemetry::new(host),
        rules: Store::new(host.state.clone(), "xray-rules"),
        groups: Store::new(host.state.clone(), "xray-groups"),
        config: Store::new(host.state.clone(), "xray-config"),
        changes: Mutex::new(()),
    })
}

impl XRay {
    fn seconds(&self) -> f64 {
        self.telemetry.now_ms() as f64 / 1000.0
    }

    fn arn(ctx: &RequestContext, rest: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:xray:{region}:{account}:{rest}")
    }

    // ----- traces

    fn put_segments(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let docs = body["TraceSegmentDocuments"]
            .as_array()
            .ok_or_else(|| invalid("TraceSegmentDocuments is required."))?;
        if docs.len() > MAX_SEGMENTS {
            return Err(invalid("Too many segment documents."));
        }
        let scope = prefix(ctx);
        let mut all = Vec::new();
        let mut unprocessed = Vec::new();
        for d in docs {
            match segment(d.as_str().unwrap_or_default()) {
                Ok(s) => all.extend(spans(&s, &scope)),
                Err((id, code, message)) => {
                    unprocessed.push(json!({"Id": id, "ErrorCode": code, "Message": message}))
                }
            }
        }
        if !all.is_empty() {
            self.telemetry.put_spans(&ctx.sandbox, all)?;
        }
        Ok(json!({ "UnprocessedTraceSegments": unprocessed }))
    }

    fn views(&self, ctx: &RequestContext, ids: &[Value]) -> (Vec<TraceView>, Vec<Value>) {
        let scope = prefix(ctx);
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for id in ids {
            let view = id
                .as_str()
                .and_then(otel_trace_id)
                .and_then(|t| view(&scope, &t, &self.telemetry.trace(&ctx.sandbox, &t)));
            match view {
                Some(v) => found.push(v),
                None => missing.push(id.clone()),
            }
        }
        (found, missing)
    }

    fn batch_get(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let ids = body["TraceIds"]
            .as_array()
            .filter(|l| !l.is_empty() && l.len() <= MAX_TRACE_IDS)
            .ok_or_else(|| invalid("TraceIds must name 1 to 5 traces."))?;
        let (found, missing) = self.views(ctx, ids);
        let traces: Vec<Value> = found
            .iter()
            .map(|t| {
                let segments: Vec<Value> = t
                    .docs
                    .iter()
                    .map(|d| json!({"Id": d["id"], "Document": d.to_string()}))
                    .collect();
                json!({"Id": t.id, "Duration": t.duration(), "LimitExceeded": false,
                       "Segments": segments})
            })
            .collect();
        Ok(json!({"Traces": traces, "UnprocessedTraceIds": missing}))
    }

    /// The traces of `[StartTime, EndTime)`, by `basis`: `TraceId`, `Event` or `Service`.
    fn window(
        &self,
        ctx: &RequestContext,
        body: &Value,
        basis: &str,
    ) -> Result<(Vec<TraceView>, f64, f64), CloudError> {
        let (Some(start), Some(end)) = (body["StartTime"].as_f64(), body["EndTime"].as_f64())
        else {
            return Err(invalid("StartTime and EndTime are required."));
        };
        if end < start {
            return Err(invalid("EndTime precedes StartTime."));
        }
        let within = |t: f64| t >= start && t <= end;
        let scope = prefix(ctx);
        let found = self
            .telemetry
            .traces(&ctx.sandbox, i64::MIN, i64::MAX)
            .into_iter()
            .filter_map(|(id, spans)| view(&scope, &id, &spans))
            .filter(|t| match basis {
                "Event" => t.nodes.iter().any(|n| n.start <= end && n.end >= start),
                "Service" => t.segments().any(|n| within(n.end)),
                // The first eight digits of a trace id are its start time.
                _ => {
                    t.id.get(2..10)
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .is_some_and(|s| within(f64::from(s)))
                }
            })
            .collect();
        Ok((found, start, end))
    }

    fn summaries(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let body = &input.body;
        let basis = match body["TimeRangeType"].as_str() {
            None => "TraceId",
            Some(b @ ("TraceId" | "Event" | "Service")) => b,
            Some(_) => return Err(invalid("TimeRangeType must be TraceId, Event or Service.")),
        };
        let filter = expression(text(body, "FilterExpression"))?;
        let (traces, ..) = self.window(ctx, body, basis)?;
        let processed = traces.len();
        let found: Vec<Value> = traces
            .iter()
            .filter(|t| matches(&filter, t))
            .map(TraceView::summary)
            .collect();
        let mut out = page(input, "TraceSummaries", found)?;
        out["ApproximateTime"] = json!(self.seconds());
        out["TracesProcessedCount"] = json!(processed);
        Ok(out)
    }

    fn service_graph(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let body = &input.body;
        let group = if text(body, "GroupName").is_empty() && text(body, "GroupARN").is_empty() {
            None
        } else {
            Some(self.group(ctx, body)?)
        };
        let filter = match &group {
            Some(g) => expression(text(g, "FilterExpression"))?,
            None => None,
        };
        let (mut traces, start, end) = self.window(ctx, body, "Event")?;
        traces.retain(|t| matches(&filter, t));
        Ok(
            json!({"StartTime": start, "EndTime": end, "Services": trace::graph(&traces),
                  "ContainsOldGroupVersions": false}),
        )
    }

    fn trace_graph(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let ids = body["TraceIds"]
            .as_array()
            .filter(|l| !l.is_empty())
            .ok_or_else(|| invalid("TraceIds is required."))?;
        let (found, _) = self.views(ctx, ids);
        Ok(json!({ "Services": trace::graph(&found) }))
    }

    // ----- sampling rules

    fn default_rule(ctx: &RequestContext) -> Value {
        json!({
            "SamplingRule": {
                "RuleName": "Default", "RuleARN": Self::arn(ctx, "sampling-rule/Default"),
                "ResourceARN": "*", "Priority": 10000, "FixedRate": 0.05, "ReservoirSize": 1,
                "ServiceName": "*", "ServiceType": "*", "Host": "*", "HTTPMethod": "*",
                "URLPath": "*", "Version": 1, "Attributes": {},
            },
            "CreatedAt": 0, "ModifiedAt": 0,
        })
    }

    fn rules(&self, ctx: &RequestContext) -> Vec<Value> {
        let mut all: BTreeMap<String, Value> = self
            .rules
            .list(&ctx.sandbox, &prefix(ctx))
            .into_iter()
            .map(|(_, r)| (text(&r["SamplingRule"], "RuleName").to_string(), r))
            .collect();
        all.entry("Default".into())
            .or_insert_with(|| Self::default_rule(ctx));
        let mut out: Vec<Value> = all.into_values().collect();
        out.sort_by_key(|r| r["SamplingRule"]["Priority"].as_i64().unwrap_or_default());
        out
    }

    /// The rule named by `RuleName` or `RuleARN`.
    fn rule(&self, ctx: &RequestContext, v: &Value) -> Result<Value, CloudError> {
        let (name, arn) = (text(v, "RuleName"), text(v, "RuleARN"));
        if name.is_empty() == arn.is_empty() {
            return Err(invalid("Specify either RuleName or RuleARN."));
        }
        self.rules(ctx)
            .into_iter()
            .find(|r| {
                text(&r["SamplingRule"], "RuleName") == name
                    || text(&r["SamplingRule"], "RuleARN") == arn
            })
            .ok_or_else(|| invalid("The sampling rule does not exist."))
    }

    fn check_rule(rule: &Value) -> Result<(), CloudError> {
        let name = text(rule, "RuleName");
        if name.is_empty() || name.len() > 32 {
            return Err(invalid("RuleName must be 1 to 32 characters."));
        }
        let priority = rule["Priority"].as_i64().unwrap_or(0);
        if !(1..=10000).contains(&priority) {
            return Err(invalid("Priority must be between 1 and 10000."));
        }
        if !rule["FixedRate"]
            .as_f64()
            .is_some_and(|r| (0.0..=1.0).contains(&r))
        {
            return Err(invalid("FixedRate must be between 0 and 1."));
        }
        if rule["ReservoirSize"].as_i64().is_none_or(|n| n < 0) {
            return Err(invalid("ReservoirSize cannot be negative."));
        }
        for k in [
            "ResourceARN",
            "ServiceName",
            "ServiceType",
            "Host",
            "HTTPMethod",
            "URLPath",
        ] {
            if text(rule, k).is_empty() {
                return Err(invalid(format!("{k} is required.")));
            }
        }
        if rule["Attributes"].as_object().is_some_and(|a| a.len() > 5) {
            return Err(invalid("A rule can have 5 attributes."));
        }
        Ok(())
    }

    fn record(r: &Value) -> Value {
        json!({"SamplingRule": r["SamplingRule"], "CreatedAt": r["CreatedAt"],
               "ModifiedAt": r["ModifiedAt"]})
    }

    fn create_rule(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut rule = body["SamplingRule"].clone();
        if !rule.is_object() {
            return Err(invalid("SamplingRule is required."));
        }
        if !rule["SamplingRateBoost"].is_null() {
            return Err(invalid("MCLE does not support SamplingRateBoost."));
        }
        Self::check_rule(&rule)?;
        if rule["Version"] != 1 {
            return Err(invalid("Version must be 1."));
        }
        let name = text(&rule, "RuleName").to_string();
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        rule["RuleARN"] = json!(Self::arn(ctx, &format!("sampling-rule/{name}")));
        if rule["Attributes"].is_null() {
            rule["Attributes"] = json!({});
        }
        let now = self.seconds();
        let record =
            json!({"SamplingRule": rule, "CreatedAt": now, "ModifiedAt": now, "tags": tags});
        let existing = self.rules(ctx);
        if existing
            .iter()
            .any(|r| text(&r["SamplingRule"], "RuleName") == name)
        {
            return Err(invalid(format!("The sampling rule {name} already exists.")));
        }
        if existing.len() > MAX_RULES {
            return Err(CloudError::invalid("Too many sampling rules.")
                .with_code("RuleLimitExceededException"));
        }
        self.rules
            .put(&ctx.sandbox, &format!("{}{name}", prefix(ctx)), &record)?;
        Ok(json!({ "SamplingRuleRecord": Self::record(&record) }))
    }

    fn update_rule(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let update = body["SamplingRuleUpdate"]
            .as_object()
            .ok_or_else(|| invalid("SamplingRuleUpdate is required."))?;
        if update.contains_key("SamplingRateBoost") {
            return Err(invalid("MCLE does not support SamplingRateBoost."));
        }
        let mut record = self.rule(ctx, &body["SamplingRuleUpdate"])?;
        let name = text(&record["SamplingRule"], "RuleName").to_string();
        for (k, v) in update {
            if matches!(k.as_str(), "RuleName" | "RuleARN") || v.is_null() {
                continue;
            }
            if name == "Default" && !matches!(k.as_str(), "FixedRate" | "ReservoirSize") {
                return Err(invalid(
                    "Only FixedRate and ReservoirSize of Default can change.",
                ));
            }
            record["SamplingRule"][k] = v.clone();
        }
        if name != "Default" {
            Self::check_rule(&record["SamplingRule"])?;
        }
        record["ModifiedAt"] = json!(self.seconds());
        self.rules
            .put(&ctx.sandbox, &format!("{}{name}", prefix(ctx)), &record)?;
        Ok(json!({ "SamplingRuleRecord": Self::record(&record) }))
    }

    fn delete_rule(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let record = self.rule(ctx, body)?;
        let name = text(&record["SamplingRule"], "RuleName");
        if name == "Default" {
            return Err(invalid("The Default rule cannot be deleted."));
        }
        self.rules
            .delete(&ctx.sandbox, &format!("{}{name}", prefix(ctx)));
        Ok(json!({ "SamplingRuleRecord": Self::record(&record) }))
    }

    fn targets(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let docs = body["SamplingStatisticsDocuments"]
            .as_array()
            .ok_or_else(|| invalid("SamplingStatisticsDocuments is required."))?;
        let rules = self.rules(ctx);
        let now = self.seconds();
        let mut targets = Vec::new();
        let mut unprocessed = Vec::new();
        for d in docs {
            let name = text(d, "RuleName");
            match rules
                .iter()
                .find(|r| text(&r["SamplingRule"], "RuleName") == name)
            {
                Some(r) => targets.push(json!({
                    "RuleName": name, "FixedRate": r["SamplingRule"]["FixedRate"],
                    "ReservoirQuota": r["SamplingRule"]["ReservoirSize"],
                    "ReservoirQuotaTTL": now + QUOTA_TTL_S as f64, "Interval": INTERVAL_S,
                })),
                None => unprocessed.push(json!({"RuleName": name, "ErrorCode": "400",
                                                "Message": "Unknown rule name."})),
            }
        }
        let modified = rules
            .iter()
            .filter_map(|r| r["ModifiedAt"].as_f64())
            .fold(0.0, f64::max);
        Ok(
            json!({"SamplingTargetDocuments": targets, "LastRuleModification": modified,
                  "UnprocessedStatistics": unprocessed}),
        )
    }

    // ----- groups

    fn default_group(ctx: &RequestContext) -> Value {
        json!({"GroupName": "Default", "GroupARN": Self::arn(ctx, "group/Default")})
    }

    fn group(&self, ctx: &RequestContext, v: &Value) -> Result<Value, CloudError> {
        let (name, arn) = (text(v, "GroupName"), text(v, "GroupARN"));
        if name.is_empty() && arn.is_empty() {
            return Err(invalid("Specify GroupName or GroupARN."));
        }
        let fits = |g: &Value| {
            (name.is_empty() || text(g, "GroupName") == name)
                && (arn.is_empty() || text(g, "GroupARN") == arn)
        };
        let default = Self::default_group(ctx);
        if fits(&default) {
            return Ok(default);
        }
        self.groups
            .list(&ctx.sandbox, &prefix(ctx))
            .into_iter()
            .map(|(_, g)| g)
            .find(fits)
            .ok_or_else(|| invalid("The group does not exist."))
    }

    fn group_out(g: &Value) -> Value {
        let mut g = g.clone();
        if let Some(o) = g.as_object_mut() {
            o.remove("tags");
        }
        g
    }

    fn insights(v: &Value) -> Value {
        json!({"InsightsEnabled": v["InsightsEnabled"] == true,
               "NotificationsEnabled": v["NotificationsEnabled"] == true})
    }

    fn create_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let name = text(body, "GroupName");
        if name.is_empty() || name.len() > 32 || name.contains('/') {
            return Err(invalid("GroupName must be 1 to 32 characters."));
        }
        let filter = text(body, "FilterExpression");
        expression(filter)?;
        let key = format!("{}{name}", prefix(ctx));
        if name == "Default" || self.groups.get(&ctx.sandbox, &key).is_some() {
            return Err(invalid(format!("The group {name} already exists.")));
        }
        if self.groups.list(&ctx.sandbox, &prefix(ctx)).len() >= MAX_GROUPS {
            return Err(invalid("Too many groups."));
        }
        let mut tags = BTreeMap::new();
        tags_of(&body["Tags"], &mut tags)?;
        let id: String = self.host.ids.hex(16).to_ascii_uppercase();
        let group = json!({
            "GroupName": name, "GroupARN": Self::arn(ctx, &format!("group/{name}/{id}")),
            "FilterExpression": filter,
            "InsightsConfiguration": Self::insights(&body["InsightsConfiguration"]),
            "tags": tags,
        });
        self.groups.put(&ctx.sandbox, &key, &group)?;
        Ok(json!({ "Group": Self::group_out(&group) }))
    }

    fn update_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut group = self.group(ctx, body)?;
        let name = text(&group, "GroupName").to_string();
        if name == "Default" {
            return Err(invalid("The Default group cannot be changed."));
        }
        if let Some(f) = body["FilterExpression"].as_str() {
            expression(f)?;
            group["FilterExpression"] = json!(f);
        }
        if body["InsightsConfiguration"].is_object() {
            group["InsightsConfiguration"] = Self::insights(&body["InsightsConfiguration"]);
        }
        self.groups
            .put(&ctx.sandbox, &format!("{}{name}", prefix(ctx)), &group)?;
        Ok(json!({ "Group": Self::group_out(&group) }))
    }

    fn delete_group(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let group = self.group(ctx, body)?;
        let name = text(&group, "GroupName");
        if name == "Default" {
            return Err(invalid("The Default group cannot be deleted."));
        }
        self.groups
            .delete(&ctx.sandbox, &format!("{}{name}", prefix(ctx)));
        Ok(json!({}))
    }

    // ----- tags

    /// Applies `change` to the tags of the rule or group with this ARN.
    fn tags(
        &self,
        ctx: &RequestContext,
        arn: &str,
        change: impl FnOnce(&mut BTreeMap<String, String>) -> Result<(), CloudError>,
    ) -> Result<BTreeMap<String, String>, CloudError> {
        for (store, member) in [
            (&self.groups, "/GroupARN"),
            (&self.rules, "/SamplingRule/RuleARN"),
        ] {
            let found = store
                .list(&ctx.sandbox, &prefix(ctx))
                .into_iter()
                .find(|(_, v)| v.pointer(member).and_then(Value::as_str) == Some(arn));
            let Some((key, mut value)) = found else {
                continue;
            };
            let mut tags: BTreeMap<String, String> = value["tags"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                .collect();
            change(&mut tags)?;
            value["tags"] = json!(tags);
            store.put(&ctx.sandbox, &key, &value)?;
            return Ok(tags);
        }
        // The Default rule exists without a record until something is written to it.
        if arn == Self::arn(ctx, "sampling-rule/Default") {
            let mut tags = BTreeMap::new();
            change(&mut tags)?;
            let mut record = Self::default_rule(ctx);
            record["tags"] = json!(tags);
            self.rules
                .put(&ctx.sandbox, &format!("{}Default", prefix(ctx)), &record)?;
            return Ok(tags);
        }
        Err(not_found(format!("Resource {arn} was not found.")))
    }

    fn encryption(&self, ctx: &RequestContext) -> Value {
        self.config
            .get(&ctx.sandbox, &format!("{}encryption", prefix(ctx)))
            .unwrap_or_else(|| json!({"Type": "NONE", "Status": "ACTIVE"}))
    }

    fn serve(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let body = &input.body;
        match op {
            "PutTraceSegments" => return self.put_segments(ctx, body),
            "PutTelemetryRecords" => {
                body["TelemetryRecords"]
                    .as_array()
                    .filter(|r| r.iter().all(|r| r["Timestamp"].is_number()))
                    .ok_or_else(|| invalid("TelemetryRecords need a Timestamp each."))?;
                return Ok(json!({}));
            }
            "BatchGetTraces" => return self.batch_get(ctx, body),
            "GetTraceSummaries" => return self.summaries(ctx, input),
            "GetServiceGraph" => return self.service_graph(ctx, input),
            "GetTraceGraph" => return self.trace_graph(ctx, body),
            _ => {}
        }
        let _guard = self.changes.lock().unwrap_or_else(|e| e.into_inner());
        match op {
            "CreateSamplingRule" => self.create_rule(ctx, body),
            "UpdateSamplingRule" => self.update_rule(ctx, body),
            "DeleteSamplingRule" => self.delete_rule(ctx, body),
            "GetSamplingRules" => page(
                input,
                "SamplingRuleRecords",
                self.rules(ctx).iter().map(Self::record).collect(),
            ),
            "GetSamplingTargets" => self.targets(ctx, body),
            "CreateGroup" => self.create_group(ctx, body),
            "UpdateGroup" => self.update_group(ctx, body),
            "DeleteGroup" => self.delete_group(ctx, body),
            "GetGroup" => Ok(json!({ "Group": Self::group_out(&self.group(ctx, body)?) })),
            "GetGroups" => page(
                input,
                "Groups",
                self.groups
                    .list(&ctx.sandbox, &prefix(ctx))
                    .iter()
                    .map(|(_, g)| Self::group_out(g))
                    .collect(),
            ),
            "TagResource" => {
                self.tags(ctx, text(body, "ResourceARN"), |tags| {
                    tags_of(&body["Tags"], tags)
                })?;
                Ok(json!({}))
            }
            "UntagResource" => {
                let keys: BTreeSet<&str> = body["TagKeys"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                self.tags(ctx, text(body, "ResourceARN"), |tags| {
                    tags.retain(|k, _| !keys.contains(k.as_str()));
                    Ok(())
                })?;
                Ok(json!({}))
            }
            "ListTagsForResource" => {
                let tags = self.tags(ctx, text(body, "ResourceARN"), |_| Ok(()))?;
                page(
                    input,
                    "Tags",
                    tags.iter()
                        .map(|(k, v)| json!({"Key": k, "Value": v}))
                        .collect(),
                )
            }
            "GetEncryptionConfig" => Ok(json!({ "EncryptionConfig": self.encryption(ctx) })),
            "PutEncryptionConfig" => {
                let config = match text(body, "Type") {
                    "NONE" => json!({"Type": "NONE", "Status": "ACTIVE"}),
                    "KMS" if !text(body, "KeyId").is_empty() => {
                        json!({"Type": "KMS", "KeyId": text(body, "KeyId"), "Status": "ACTIVE"})
                    }
                    _ => return Err(invalid("Type must be NONE, or KMS with a KeyId.")),
                };
                self.config
                    .put(&ctx.sandbox, &format!("{}encryption", prefix(ctx)), &config)?;
                Ok(json!({ "EncryptionConfig": config }))
            }
            name => Err(CloudError::not_implemented("xray", name)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for XRay {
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
        Ok(OpOutput::json(self.serve(ctx, meta.name, &input)?))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn filters_parse_or_are_rejected() {
        for ok in [
            "ok",
            "!ok",
            "fault = true OR error = false",
            "service(\"a\") { responsetime > 1.5 }",
            "edge(\"a\", \"b\") AND (http.status = 500)",
            "annotation[customer] = \"x\"",
            "annotation.tier",
            "http.url CONTAINS \"/x\"",
        ] {
            assert!(filter::parse(ok).is_some(), "{ok}");
        }
        for bad in [
            "group.name = \"a\"",
            "rootcause.fault.service { name = \"a\" }",
            "service(id(name: \"a\", type: \"b\"))",
            "http.url > \"a\"",
            "ok AND",
            "(((ok",
        ] {
            assert!(filter::parse(bad).is_none(), "{bad}");
        }
        assert!(filter::parse(&"!".repeat(10_000)).is_none());
        assert!(filter::parse(&format!("ok{}", " AND ok".repeat(500))).is_some());
        assert!(filter::parse(&format!("ok{}", " AND ok".repeat(100_000))).is_none());
    }
}
