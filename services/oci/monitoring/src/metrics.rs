//! Custom metrics, Monitoring Query Language (MQL) and alarm evaluation on the telemetry engine.
//!
//! MQL: `Name[1m]{dim = "v", other != "x*"}.grouping().mean() > 80`, with `.groupBy(d, …)`,
//! the statistics `mean`, `sum`, `count`, `max`, `min`, `rate` and `percentile(0.9)`, and the
//! conditions `>`, `>=`, `<`, `<=`, `==`, `!=`, `in (a, b)`, `not in (a, b)` and `.absent()`.

use crate::Monitoring;
use mcle_cloud_oci::ocid::invalid;
use mcle_cloud_oci::ts;
use mcle_engine_pubsub::relay;
use mcle_engine_telemetry::{MetricId, Sample, SCOPE};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_PAST_MS: i64 = 2 * 3600 * 1000;
const MAX_FUTURE_MS: i64 = 10 * 60 * 1000;
const HISTORY_KEEP: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub enum Cond {
    Cmp(String, f64),
    Range(f64, f64, bool),
    Absent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mql {
    pub metric: String,
    pub interval_ms: i64,
    pub dims: Vec<(String, bool, String)>,
    /// `None`: one result per series; `Some([])`: `grouping()`; `Some(keys)`: `groupBy(keys)`.
    pub group: Option<Vec<String>>,
    pub stat: String,
    pub cond: Option<Cond>,
}

struct Lx<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lx<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, t: &str) -> bool {
        self.ws();
        if self.s[self.i..].starts_with(t.as_bytes()) {
            self.i += t.len();
            true
        } else {
            false
        }
    }
    fn expect(&mut self, t: &str) -> Result<(), String> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(format!("expected '{t}' at position {}", self.i))
        }
    }
    fn word(&mut self) -> Result<String, String> {
        self.ws();
        let st = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'_')
        {
            self.i += 1;
        }
        if st == self.i {
            return Err(format!("expected a name at position {st}"));
        }
        Ok(String::from_utf8_lossy(&self.s[st..self.i]).into())
    }
    fn number(&mut self) -> Result<f64, String> {
        self.ws();
        let st = self.i;
        while self.i < self.s.len()
            && (self.s[self.i].is_ascii_digit()
                || matches!(self.s[self.i], b'.' | b'-' | b'e' | b'E'))
        {
            self.i += 1;
        }
        String::from_utf8_lossy(&self.s[st..self.i])
            .parse()
            .map_err(|_| format!("expected a number at position {st}"))
    }
    fn quoted(&mut self) -> Result<String, String> {
        self.ws();
        if self.s.get(self.i) != Some(&b'"') {
            return self.word();
        }
        let st = self.i + 1;
        let end = self.s[st..]
            .iter()
            .position(|&c| c == b'"')
            .ok_or("unterminated string")?;
        self.i = st + end + 1;
        Ok(String::from_utf8_lossy(&self.s[st..st + end]).into())
    }
}

fn interval_ms(s: &str) -> Option<i64> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = n.parse().ok()?;
    let k = match unit {
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    (n > 0).then_some(n * k)
}

pub fn parse(src: &str) -> Result<Mql, String> {
    let mut l = Lx {
        s: src.trim().as_bytes(),
        i: 0,
    };
    let metric = l.word()?;
    l.expect("[")?;
    let iv = l.word()?;
    let interval_ms = interval_ms(&iv).ok_or_else(|| format!("invalid interval '{iv}'"))?;
    l.expect("]")?;
    let mut dims = vec![];
    if l.eat("{") {
        loop {
            let k = l.word()?;
            let neg = if l.eat("!=") {
                true
            } else if l.eat("=~") || l.eat("=") {
                false
            } else {
                return Err(format!("expected '=' after dimension {k}"));
            };
            dims.push((k, neg, l.quoted()?));
            if !l.eat(",") {
                break;
            }
        }
        l.expect("}")?;
    }
    let mut group = None;
    let mut stat = None;
    let mut cond = None;
    while l.eat(".") {
        let f = l.word()?;
        l.expect("(")?;
        match f.as_str() {
            "grouping" => group = Some(vec![]),
            "groupBy" => {
                let mut keys = vec![l.word()?];
                while l.eat(",") {
                    keys.push(l.word()?);
                }
                group = Some(keys);
            }
            "mean" | "sum" | "count" | "max" | "min" | "rate" => stat = Some(f),
            "percentile" => {
                let p = l.number()?;
                if !(0.0..=1.0).contains(&p) {
                    return Err("percentile must be between 0 and 1".into());
                }
                stat = Some(format!("p{}", p * 100.0));
            }
            "absent" => cond = Some(Cond::Absent),
            other => return Err(format!("unsupported function '{other}'")),
        }
        l.expect(")")?;
    }
    let stat = stat.ok_or("a statistic such as mean() is required")?;
    if cond.is_none() {
        for op in [">=", "<=", "==", "!=", ">", "<"] {
            if l.eat(op) {
                cond = Some(Cond::Cmp(op.into(), l.number()?));
                break;
            }
        }
    }
    if cond.is_none() {
        let not = l.eat("not");
        if l.eat("in") {
            l.expect("(")?;
            let a = l.number()?;
            l.expect(",")?;
            let b = l.number()?;
            l.expect(")")?;
            cond = Some(Cond::Range(a.min(b), a.max(b), not));
        } else if not {
            return Err("expected 'in' after 'not'".into());
        }
    }
    l.ws();
    if l.i != l.s.len() {
        return Err(format!("unexpected text at position {}", l.i));
    }
    Ok(Mql {
        metric,
        interval_ms,
        dims,
        group,
        stat,
        cond,
    })
}

fn glob(pat: &str, v: &str) -> bool {
    let mut parts = pat.split('*');
    let Some(mut rest) = parts.next().and_then(|p| v.strip_prefix(p)) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty();
    };
    for p in parts {
        let Some(at) = rest.find(p) else {
            return false;
        };
        rest = &rest[at + p.len()..];
    }
    rest.ends_with(last)
}

impl Cond {
    fn holds(&self, v: f64) -> bool {
        match self {
            Cond::Cmp(op, t) => match op.as_str() {
                ">" => v > *t,
                ">=" => v >= *t,
                "<" => v < *t,
                "<=" => v <= *t,
                "==" => v == *t,
                _ => v != *t,
            },
            Cond::Range(a, b, not) => ((*a..=*b).contains(&v)) != *not,
            Cond::Absent => false,
        }
    }
}

pub fn namespace(compartment: &str, ns: &str) -> String {
    format!("{compartment}{SCOPE}{ns}")
}

fn time_ms(s: &str) -> Option<i64> {
    OffsetDateTime::parse(s, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn iso(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map(ts)
        .unwrap_or_default()
}

fn valid_namespace(ns: &str) -> bool {
    ns.starts_with(|c: char| c.is_ascii_lowercase())
        && ns
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !ns.starts_with("oci_")
        && !ns.starts_with("oracle_")
}

/// One result series of a query: its dimensions and `(bucket start, value)` points.
pub struct Series {
    pub dims: BTreeMap<String, String>,
    pub points: Vec<(i64, f64)>,
}

impl Monitoring {
    pub(crate) fn post_metric_data(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let items = body["metricData"]
            .as_array()
            .filter(|m| !m.is_empty())
            .ok_or_else(|| invalid("metricData must contain at least one metric."))?;
        let now = self.telemetry.now_ms();
        let mut failed = vec![];
        let mut ok = vec![];
        for m in items {
            let check = || -> Result<(MetricId, Option<String>, Vec<Sample>), String> {
                let ns = m["namespace"].as_str().unwrap_or_default();
                if !valid_namespace(ns) {
                    return Err(format!("Invalid namespace '{ns}': use lowercase letters, digits and underscores, not starting with oci_ or oracle_."));
                }
                let name = m["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or("name is required.")?;
                let comp = m["compartmentId"]
                    .as_str()
                    .filter(|c| !c.is_empty())
                    .ok_or("compartmentId is required.")?;
                let dims: BTreeMap<String, String> = m["dimensions"]
                    .as_object()
                    .filter(|d| !d.is_empty())
                    .ok_or("At least one dimension is required.")?
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            v.as_str().map_or_else(|| v.to_string(), str::to_string),
                        )
                    })
                    .collect();
                let mut samples = vec![];
                for p in m["datapoints"].as_array().into_iter().flatten() {
                    let t = p["timestamp"]
                        .as_str()
                        .and_then(time_ms)
                        .ok_or("Each datapoint needs a valid timestamp.")?;
                    if t < now - MAX_PAST_MS || t > now + MAX_FUTURE_MS {
                        return Err(format!("Timestamp {} is outside the accepted window (2 hours past, 10 minutes ahead).", iso(t)));
                    }
                    let v = p["value"].as_f64().ok_or("Each datapoint needs a value.")?;
                    let n = p["count"].as_f64().filter(|c| *c >= 1.0).unwrap_or(1.0);
                    samples.push(Sample::set(t, v * n, n, v, v));
                }
                if samples.is_empty() {
                    return Err("At least one datapoint is required.".into());
                }
                let id = MetricId {
                    namespace: namespace(comp, ns),
                    name: name.to_string(),
                    dims,
                };
                Ok((
                    id,
                    m["metadata"]["unit"].as_str().map(str::to_string),
                    samples,
                ))
            };
            match check() {
                Ok(x) => ok.push(x),
                Err(msg) => failed.push(json!({"metricData": m, "message": msg})),
            }
        }
        if !failed.is_empty() && body["batchAtomicity"] == "ATOMIC" {
            return Err(invalid(failed[0]["message"].as_str().unwrap_or_default()));
        }
        let mut touched = vec![];
        for (id, unit, samples) in ok {
            self.telemetry
                .put_metric(&ctx.sandbox, &id, unit.as_deref(), samples)?;
            if !touched.contains(&id.namespace) {
                touched.push(id.namespace.clone());
            }
        }
        for alarm in self.ocids.all(ctx, &crate::KINDS[0], None) {
            let ns = namespace(
                alarm["metricCompartmentId"].as_str().unwrap_or_default(),
                alarm["namespace"].as_str().unwrap_or_default(),
            );
            if touched.contains(&ns) {
                self.evaluate(ctx, &alarm)?;
            }
        }
        Ok(OpOutput::json(json!({
            "failedMetricsCount": failed.len(),
            "failedMetrics": failed,
        })))
    }

    /// The series of `q` over `[start, end)`, its condition applied to each point.
    pub(crate) fn run(
        &self,
        ctx: &RequestContext,
        nskey: &str,
        q: &Mql,
        start: i64,
        end: i64,
        filter: bool,
    ) -> Vec<Series> {
        let matches = |id: &MetricId| {
            id.namespace == nskey
                && id.name == q.metric
                && q.dims.iter().all(|(k, neg, pat)| {
                    let hit = id.dims.get(k).is_some_and(|v| glob(pat, v));
                    hit != *neg
                })
        };
        let ids: Vec<MetricId> = self
            .telemetry
            .metrics(&ctx.sandbox, &matches)
            .into_iter()
            .map(|m| m.id)
            .collect();
        let mut groups: Vec<(BTreeMap<String, String>, Vec<MetricId>)> = vec![];
        for id in ids {
            let key: BTreeMap<String, String> = match &q.group {
                None => id.dims.clone(),
                Some(keys) => keys
                    .iter()
                    .filter_map(|k| id.dims.get(k).map(|v| (k.clone(), v.clone())))
                    .collect(),
            };
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, v)) => v.push(id),
                None => groups.push((key, vec![id])),
            }
        }
        let start = start.div_euclid(q.interval_ms) * q.interval_ms;
        groups
            .into_iter()
            .map(|(dims, members)| {
                let buckets = self.telemetry.buckets_of(
                    &ctx.sandbox,
                    &|id| members.contains(id),
                    start,
                    end,
                    q.interval_ms,
                );
                let points = buckets
                    .iter()
                    .filter_map(|b| {
                        let v = match q.stat.as_str() {
                            "rate" => b.stat("sum").map(|s| s / (q.interval_ms as f64 / 1000.0)),
                            s => b.stat(s),
                        }?;
                        Some((b.start_ms, v))
                    })
                    .filter(|(_, v)| !filter || q.cond.as_ref().is_none_or(|c| c.holds(*v)))
                    .collect();
                Series { dims, points }
            })
            .collect()
    }

    pub(crate) fn summarize(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let comp = input
            .query("compartmentId")
            .ok_or_else(|| invalid("compartmentId is required."))?;
        let ns = b["namespace"]
            .as_str()
            .ok_or_else(|| invalid("namespace is required."))?;
        let src = b["query"]
            .as_str()
            .ok_or_else(|| invalid("query is required."))?;
        let mut q = parse(src).map_err(|m| invalid(format!("Invalid query: {m}")))?;
        if let Some(r) = b["resolution"].as_str() {
            q.interval_ms =
                interval_ms(r).ok_or_else(|| invalid(format!("Invalid resolution '{r}'.")))?;
        }
        let now = self.telemetry.now_ms();
        let end = b["endTime"].as_str().and_then(time_ms).unwrap_or(now);
        let start = b["startTime"]
            .as_str()
            .and_then(time_ms)
            .unwrap_or(end - 3_600_000);
        let resolution = b["resolution"].as_str().map_or_else(
            || src[src.find('[').map_or(0, |i| i + 1)..src.find(']').unwrap_or(0)].to_string(),
            str::to_string,
        );
        let out: Vec<Value> = self
            .run(ctx, &namespace(comp, ns), &q, start, end, true)
            .into_iter()
            .filter(|s| !s.points.is_empty())
            .map(|s| {
                json!({
                    "namespace": ns,
                    "resourceGroup": null,
                    "compartmentId": comp,
                    "name": q.metric,
                    "dimensions": s.dims,
                    "metadata": {},
                    "resolution": resolution,
                    "aggregatedDatapoints": s.points.iter()
                        .map(|(t, v)| json!({"timestamp": iso(*t), "value": v}))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(OpOutput::json(Value::Array(out)))
    }

    pub(crate) fn list_metrics(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let comp = input
            .query("compartmentId")
            .ok_or_else(|| invalid("compartmentId is required."))?;
        let prefix = format!("{comp}{SCOPE}");
        let filters: Vec<(String, String)> = b["dimensionFilters"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
            .collect();
        let keep = |id: &MetricId| {
            id.namespace.starts_with(&prefix)
                && b["namespace"]
                    .as_str()
                    .is_none_or(|n| id.namespace[prefix.len()..] == *n)
                && b["name"].as_str().is_none_or(|n| id.name == n)
                && filters.iter().all(|(k, v)| id.dims.get(k) == Some(v))
        };
        let groups: Option<Vec<String>> = b["groupBy"].as_array().map(|g| {
            g.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        });
        let mut out: Vec<Value> = vec![];
        for m in self.telemetry.metrics(&ctx.sandbox, &keep) {
            let ns = &m.id.namespace[prefix.len()..];
            let item = match &groups {
                None => json!({"name": m.id.name, "namespace": ns, "compartmentId": comp,
                               "dimensions": m.id.dims, "resourceGroup": null}),
                Some(g) => {
                    let mut o = Map::new();
                    for k in g {
                        match k.as_str() {
                            "namespace" => o.insert(k.clone(), json!(ns)),
                            "name" => o.insert(k.clone(), json!(m.id.name)),
                            "resourceGroup" => o.insert(k.clone(), Value::Null),
                            d => o.insert("dimensions".into(), json!({ d: m.id.dims.get(d) })),
                        };
                    }
                    o.insert("compartmentId".into(), json!(comp));
                    Value::Object(o)
                }
            };
            if !out.contains(&item) {
                out.push(item);
            }
        }
        Ok(OpOutput::json(Value::Array(out)))
    }

    /// The alarm's status now, recording a transition (and notifying its destinations).
    pub(crate) fn evaluate(
        &self,
        ctx: &RequestContext,
        alarm: &Value,
    ) -> Result<Value, CloudError> {
        let id = alarm["id"].as_str().unwrap_or_default();
        let now = self.telemetry.now_ms();
        let suppressed = {
            let s = &alarm["suppression"];
            let from = s["timeSuppressFrom"].as_str().and_then(time_ms);
            let until = s["timeSuppressUntil"].as_str().and_then(time_ms);
            from.zip(until).is_some_and(|(a, b)| a <= now && now < b)
        };
        let mut state: Value = self
            .history
            .get(&ctx.sandbox, id)
            .unwrap_or_else(|| json!({"status": "OK", "entries": []}));
        let status = if suppressed {
            "SUSPENDED".to_string()
        } else if alarm["isEnabled"] == false {
            state["status"].as_str().unwrap_or("OK").to_string()
        } else {
            let firing = parse(alarm["query"].as_str().unwrap_or_default())
                .ok()
                .is_some_and(|q| {
                    let comp = alarm["metricCompartmentId"].as_str().unwrap_or_default();
                    let ns = alarm["namespace"].as_str().unwrap_or_default();
                    let series = self.run(
                        ctx,
                        &namespace(comp, ns),
                        &q,
                        now - 2 * q.interval_ms,
                        now + 1,
                        false,
                    );
                    match &q.cond {
                        Some(Cond::Absent) => series.iter().all(|s| s.points.is_empty()),
                        Some(c) => series
                            .iter()
                            .any(|s| s.points.last().is_some_and(|(_, v)| c.holds(*v))),
                        None => false,
                    }
                });
            if firing { "FIRING" } else { "OK" }.to_string()
        };
        let old = state["status"].as_str().unwrap_or("OK").to_string();
        if old != status {
            let at = iso(now);
            if status == "FIRING" {
                state["timestampTriggered"] = json!(at);
            }
            let summary = format!("State transitioned from {old} to {status}");
            let entries = state["entries"].as_array_mut();
            if let Some(e) = entries {
                e.push(json!({"summary": summary, "timestamp": at,
                              "timestampTriggered": state_triggered(&status, &at),
                              "alarmSummary": alarm["alarmSummary"]}));
                if e.len() > HISTORY_KEEP {
                    e.drain(..e.len() - HISTORY_KEEP);
                }
            }
            state["status"] = json!(status);
            self.history.put(&ctx.sandbox, id, &state)?;
            if matches!(
                (old.as_str(), status.as_str()),
                ("OK", "FIRING") | ("FIRING", "OK")
            ) {
                self.notify(ctx, alarm, &old, &status, now);
            }
        }
        Ok(state)
    }

    fn notify(&self, ctx: &RequestContext, alarm: &Value, old: &str, new: &str, now: i64) {
        let msg = json!({
            "dedupeKey": alarm["id"],
            "title": alarm["displayName"],
            "body": alarm["body"],
            "type": format!("{}_TO_{}", old, new),
            "severity": alarm["severity"],
            "timestampEpochMillis": now,
            "timestamp": iso(now),
            "alarmMetaData": [{
                "id": alarm["id"], "status": new, "severity": alarm["severity"],
                "namespace": alarm["namespace"], "query": alarm["query"],
            }],
            "version": 1.5,
        });
        for topic in alarm["destinations"].as_array().into_iter().flatten() {
            let topic = topic.as_str().unwrap_or_default();
            relay::send(
                &self.host,
                ctx,
                &ctx.scope,
                "oci:ons:Publish",
                topic,
                json!({"topicId": topic, "body": msg.to_string(), "title": alarm["displayName"],
                       "messageType": "JSON"}),
            );
        }
    }

    pub(crate) fn alarms_status(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let comp = input
            .query("compartmentId")
            .ok_or_else(|| invalid("compartmentId is required."))?;
        let mut out = vec![];
        for alarm in self.ocids.all(ctx, &crate::KINDS[0], Some(comp)) {
            if alarm["lifecycleState"] != "ACTIVE" || alarm["isEnabled"] == false {
                continue;
            }
            if input
                .query("displayName")
                .is_some_and(|n| alarm["displayName"] != n)
            {
                continue;
            }
            let st = self.evaluate(ctx, &alarm)?;
            if input.query("status").is_some_and(|s| st["status"] != s) {
                continue;
            }
            out.push(json!({
                "id": alarm["id"], "displayName": alarm["displayName"], "severity": alarm["severity"],
                "ruleName": alarm["ruleName"], "timestampTriggered": st["timestampTriggered"],
                "alarmSummary": alarm["alarmSummary"], "status": st["status"],
                "suppression": alarm["suppression"],
            }));
        }
        Ok(OpOutput::json(Value::Array(out)))
    }

    pub(crate) fn alarm_history(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("alarmId").unwrap_or_default();
        let alarm = self.ocids.get(ctx, &crate::KINDS[0], id)?;
        let st = self.evaluate(ctx, &alarm)?;
        let mut entries = st["entries"].as_array().cloned().unwrap_or_default();
        entries.reverse();
        Ok(OpOutput::json(json!({
            "alarmId": id,
            "isEnabled": alarm["isEnabled"],
            "entries": entries,
        })))
    }
}

fn state_triggered(status: &str, at: &str) -> Value {
    if status == "FIRING" {
        json!(at)
    } else {
        Value::Null
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn queries() {
        let q = parse(
            r#"CpuUtilization[5m]{host = "web*", env != "dev"}.groupBy(host).percentile(0.9) > 80"#,
        )
        .unwrap();
        assert_eq!(q.metric, "CpuUtilization");
        assert_eq!(q.interval_ms, 300_000);
        assert_eq!(q.dims[1], ("env".into(), true, "dev".into()));
        assert_eq!(q.group, Some(vec!["host".into()]));
        assert_eq!(q.stat, "p90");
        assert_eq!(q.cond, Some(Cond::Cmp(">".into(), 80.0)));
        let q = parse("Latency[1m].grouping().mean() not in (10, 20)").unwrap();
        assert_eq!(q.cond, Some(Cond::Range(10.0, 20.0, true)));
        assert!(!q.cond.unwrap().holds(15.0));
        assert_eq!(
            parse("Errors[1h].count().absent()").unwrap().cond,
            Some(Cond::Absent)
        );
        assert!(parse("Cpu[1x].mean()").is_err());
        assert!(parse("Cpu[1m]").is_err());
        assert!(glob("web*", "web-1") && !glob("web*", "db") && glob("*-1", "web-1"));
        assert!(!glob(&"*a".repeat(30_000), &"a".repeat(100)));
        assert!(
            valid_namespace("my_app") && !valid_namespace("oci_compute") && !valid_namespace("App")
        );
    }
}
