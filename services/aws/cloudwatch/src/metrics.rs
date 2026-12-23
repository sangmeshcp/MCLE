use crate::{err, num, parent, CloudWatch};
use mcle_engine_telemetry::{Bucket, MetricId, Sample, SCOPE};
use mcle_sdk::{error::ErrorKind, CloudError, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const PAGE: usize = 500;

pub(crate) fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "InvalidParameterValue", msg)
}

/// Milliseconds from an epoch-seconds number or an RFC 3339 string.
pub(crate) fn ts_ms(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_f64().map(|s| (s * 1000.0) as i64),
        Value::String(s) => OffsetDateTime::parse(s, &Rfc3339)
            .ok()
            .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
            .or_else(|| s.parse::<f64>().ok().map(|x| (x * 1000.0) as i64)),
        _ => None,
    }
}

pub(crate) fn iso(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

fn list<'a>(v: &'a Value, k: &str) -> impl Iterator<Item = &'a Value> {
    v.get(k).and_then(Value::as_array).into_iter().flatten()
}

pub(crate) fn dims(v: &Value) -> BTreeMap<String, String> {
    list(v, "Dimensions")
        .filter_map(|d| {
            let n = d.get("Name")?.as_str()?;
            let v = d.get("Value").and_then(Value::as_str).unwrap_or_default();
            Some((n.to_string(), v.to_string()))
        })
        .collect()
}

fn dims_out(d: &BTreeMap<String, String>) -> Value {
    d.iter()
        .map(|(k, v)| json!({"Name": k, "Value": v}))
        .collect()
}

pub(crate) fn scoped(ctx: &RequestContext, namespace: &str) -> String {
    format!("{}{SCOPE}{namespace}", parent(ctx))
}

fn unscoped(namespace: &str) -> &str {
    namespace.split_once(SCOPE).map_or(namespace, |(_, n)| n)
}

pub(crate) fn metric_id(ctx: &RequestContext, namespace: &str, v: &Value) -> MetricId {
    MetricId {
        namespace: scoped(ctx, namespace),
        name: v["MetricName"].as_str().unwrap_or_default().to_string(),
        dims: dims(v),
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn window(ctx: &CloudWatch, b: &Value) -> Result<(i64, i64), CloudError> {
    let start = ts_ms(&b["StartTime"]).ok_or_else(|| invalid("StartTime is required."))?;
    let end = ts_ms(&b["EndTime"]).unwrap_or_else(|| ctx.telemetry.now_ms());
    if end <= start {
        return Err(invalid(
            "The parameter StartTime must be less than the parameter EndTime.",
        ));
    }
    Ok((start, end))
}

fn period_ms(v: &Value) -> Result<i64, CloudError> {
    let p = num(&v["Period"]).unwrap_or(60.0) as i64;
    if p < 1 || (p >= 60 && p % 60 != 0) || (p < 60 && ![1, 5, 10, 20, 30].contains(&p)) {
        return Err(invalid(
            "The parameter Period must be 1, 5, 10, 20, 30, or a multiple of 60.",
        ));
    }
    Ok(p * 1000)
}

fn aligned(start: i64, period: i64) -> i64 {
    start.div_euclid(period) * period
}

impl CloudWatch {
    pub(crate) fn metrics(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "PutMetricData" => self.put_metric_data(ctx, b),
            "GetMetricStatistics" => self.get_metric_statistics(ctx, b),
            "GetMetricData" => self.get_metric_data(ctx, b),
            "ListMetrics" => self.list_metrics(ctx, b),
            other => Err(CloudError::not_implemented("cloudwatch", other)),
        }
    }

    fn put_metric_data(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let ns = s(b, "Namespace");
        if ns.is_empty() || ns.starts_with("AWS/") || ns.starts_with(':') {
            return Err(invalid(format!(
                "The value {ns} for parameter Namespace is invalid."
            )));
        }
        let now = self.telemetry.now_ms();
        let mut touched = BTreeSet::new();
        for d in list(b, "MetricData") {
            let id = metric_id(ctx, &ns, d);
            if id.name.is_empty() {
                return Err(invalid(
                    "The parameter MetricData.member.MetricName is required.",
                ));
            }
            let t = ts_ms(&d["Timestamp"]).unwrap_or(now);
            let sample = if let Some(v) = num(&d["Value"]) {
                Sample::value(t, v)
            } else if let Some(sv) = d.get("StatisticValues").filter(|v| v.is_object()) {
                let f = |k: &str| num(&sv[k]).unwrap_or_default();
                Sample::set(t, f("Sum"), f("SampleCount"), f("Minimum"), f("Maximum"))
            } else if let Some(vals) = d.get("Values").and_then(Value::as_array) {
                let counts: Vec<f64> = list(d, "Counts").filter_map(num).collect();
                let mut x = Sample::set(t, 0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY);
                for (i, v) in vals.iter().filter_map(num).enumerate() {
                    let c = counts.get(i).copied().unwrap_or(1.0);
                    x.sum += v * c;
                    x.count += c;
                    x.min = x.min.min(v);
                    x.max = x.max.max(v);
                    x.values
                        .extend(std::iter::repeat_n(v, c.clamp(0.0, 1000.0) as usize));
                }
                if x.count == 0.0 {
                    continue;
                }
                x
            } else {
                return Err(invalid(
                    "The parameter MetricData.member.Value is required.",
                ));
            };
            let unit = d.get("Unit").and_then(Value::as_str);
            self.telemetry
                .put_metric(&ctx.sandbox, &id, unit, vec![sample])?;
            touched.insert(id);
        }
        self.evaluate_alarms(ctx, &|id| touched.contains(id))?;
        Ok(json!({}))
    }

    fn get_metric_statistics(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let id = metric_id(ctx, &s(b, "Namespace"), b);
        let (start, end) = window(self, b)?;
        let period = period_ms(b)?;
        let stats: Vec<String> = list(b, "Statistics")
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        let ext: Vec<String> = list(b, "ExtendedStatistics")
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect();
        if stats.is_empty() == ext.is_empty() {
            return Err(invalid(
                "Exactly one of Statistics or ExtendedStatistics must be specified.",
            ));
        }
        let unit = self
            .telemetry
            .metrics(&ctx.sandbox, &|m| *m == id)
            .first()
            .and_then(|m| m.unit.clone())
            .unwrap_or_else(|| "None".into());
        let points: Vec<Value> = self
            .telemetry
            .buckets(&ctx.sandbox, &id, aligned(start, period), end, period)
            .iter()
            .filter(|k| k.start_ms + period > start)
            .map(|k| {
                let mut p = json!({"Timestamp": iso(k.start_ms), "Unit": unit});
                for st in &stats {
                    if let Some(v) = k.stat(st) {
                        p[st] = json!(v);
                    }
                }
                if !ext.is_empty() {
                    let m: Map<String, Value> = ext
                        .iter()
                        .filter_map(|e| k.stat(e).map(|v| (e.clone(), json!(v))))
                        .collect();
                    p["ExtendedStatistics"] = Value::Object(m);
                }
                p
            })
            .collect();
        Ok(json!({"Label": id.name, "Datapoints": points}))
    }

    fn get_metric_data(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let (start, end) = window(self, b)?;
        let ascending = s(b, "ScanBy") == "TimestampAscending";
        let max = num(&b["MaxDatapoints"]).map_or(100_800, |n| n as usize);
        let queries: Vec<&Value> = list(b, "MetricDataQueries").collect();
        if queries.is_empty() {
            return Err(invalid("The parameter MetricDataQueries is required."));
        }
        let mut series: BTreeMap<String, BTreeMap<i64, f64>> = BTreeMap::new();
        let mut results = vec![];
        // Metric queries first, so expressions may refer to any of them.
        let mut ordered = queries.clone();
        ordered.sort_by_key(|q| q.get("Expression").is_some());
        for q in ordered {
            let qid = s(q, "Id");
            if qid.is_empty() || !qid.starts_with(|c: char| c.is_ascii_lowercase()) {
                return Err(invalid(format!(
                    "The value {qid} for parameter MetricDataQueries.member.Id is invalid."
                )));
            }
            let (label, points) = if let Some(ms) = q.get("MetricStat") {
                let m = &ms["Metric"];
                let id = metric_id(ctx, &s(m, "Namespace"), m);
                let period = period_ms(ms)?;
                let stat = s(ms, "Stat");
                let pts: BTreeMap<i64, f64> = self
                    .telemetry
                    .buckets(&ctx.sandbox, &id, aligned(start, period), end, period)
                    .iter()
                    .filter_map(|k: &Bucket| k.stat(&stat).map(|v| (k.start_ms, v)))
                    .collect();
                (id.name.clone(), pts)
            } else if let Some(e) = q.get("Expression").and_then(Value::as_str) {
                let v = expr::eval(e, &series)
                    .map_err(|m| invalid(format!("Error in expression '{qid}': {m}")))?;
                (qid.clone(), v)
            } else {
                return Err(invalid(
                    "Each MetricDataQuery needs a MetricStat or an Expression.",
                ));
            };
            series.insert(qid.clone(), points.clone());
            if q["ReturnData"] == false || q["ReturnData"] == "false" {
                continue;
            }
            let mut pts: Vec<(i64, f64)> = points.into_iter().collect();
            if !ascending {
                pts.reverse();
            }
            pts.truncate(max);
            results.push(json!({
                "Id": qid,
                "Label": q.get("Label").and_then(Value::as_str).map_or(label, str::to_string),
                "Timestamps": pts.iter().map(|(t, _)| iso(*t)).collect::<Vec<_>>(),
                "Values": pts.iter().map(|(_, v)| *v).collect::<Vec<_>>(),
                "StatusCode": "Complete",
            }));
        }
        let order: Vec<String> = queries.iter().map(|q| s(q, "Id")).collect();
        results.sort_by_key(|r| order.iter().position(|o| r["Id"] == o.as_str()));
        Ok(json!({"MetricDataResults": results, "Messages": []}))
    }

    fn list_metrics(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let ns = b
            .get("Namespace")
            .and_then(Value::as_str)
            .map(|n| scoped(ctx, n));
        let name = b.get("MetricName").and_then(Value::as_str);
        let filters: Vec<(String, Option<String>)> = list(b, "Dimensions")
            .map(|d| {
                (
                    s(d, "Name"),
                    d.get("Value").and_then(Value::as_str).map(str::to_string),
                )
            })
            .collect();
        let recent = s(b, "RecentlyActive") == "PT3H";
        let cutoff = self.telemetry.now_ms() - 3 * 3_600_000;
        let prefix = format!("{}{SCOPE}", parent(ctx));
        let found = self.telemetry.metrics(&ctx.sandbox, &|m| {
            m.namespace.starts_with(&prefix)
                && ns.as_ref().is_none_or(|n| *n == m.namespace)
                && name.is_none_or(|n| n == m.name)
                && filters.iter().all(|(k, v)| {
                    m.dims
                        .get(k)
                        .is_some_and(|x| v.as_ref().is_none_or(|v| v == x))
                })
        });
        let found: Vec<_> = found
            .into_iter()
            .filter(|m| !recent || m.last_ms.is_some_and(|t| t >= cutoff))
            .collect();
        let at = match b.get("NextToken").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => t.parse().map_err(|_| invalid("Invalid NextToken."))?,
            _ => 0usize,
        };
        let page: Vec<Value> = found
            .iter()
            .skip(at)
            .take(PAGE)
            .map(|m| json!({"Namespace": unscoped(&m.id.namespace), "MetricName": m.id.name, "Dimensions": dims_out(&m.id.dims)}))
            .collect();
        let mut out = json!({ "Metrics": page });
        if at + PAGE < found.len() {
            out["NextToken"] = json!((at + PAGE).to_string());
        }
        Ok(out)
    }
}

/// Metric math: query ids, numbers, `+ - * /`, parentheses, and `SUM`, `AVG`, `MIN`, `MAX`
/// over `METRICS()` or a list of ids.
mod expr {
    use std::collections::BTreeMap;

    type Series = BTreeMap<i64, f64>;

    #[derive(Clone, Debug)]
    enum V {
        Num(f64),
        S(Series),
    }

    struct P<'a> {
        t: Vec<String>,
        i: usize,
        nesting: usize,
        env: &'a BTreeMap<String, Series>,
    }

    fn lex(src: &str) -> Result<Vec<String>, String> {
        let mut out = vec![];
        let c: Vec<char> = src.chars().collect();
        let mut i = 0;
        while i < c.len() {
            let ch = c[i];
            if ch.is_whitespace() {
                i += 1;
            } else if "+-*/(),".contains(ch) {
                out.push(ch.to_string());
                i += 1;
            } else if ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' {
                let st = i;
                while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '.') {
                    i += 1;
                }
                out.push(c[st..i].iter().collect());
            } else {
                return Err(format!("unexpected character '{ch}'"));
            }
        }
        Ok(out)
    }

    fn bin(a: V, b: V, op: &str) -> V {
        let f = |x: f64, y: f64| match op {
            "+" => x + y,
            "-" => x - y,
            "*" => x * y,
            _ => x / y,
        };
        match (a, b) {
            (V::Num(x), V::Num(y)) => V::Num(f(x, y)),
            (V::S(s), V::Num(y)) => V::S(s.into_iter().map(|(t, x)| (t, f(x, y))).collect()),
            (V::Num(x), V::S(s)) => V::S(s.into_iter().map(|(t, y)| (t, f(x, y))).collect()),
            (V::S(a), V::S(b)) => V::S(
                a.into_iter()
                    .filter_map(|(t, x)| b.get(&t).map(|y| (t, f(x, *y))))
                    .collect(),
            ),
        }
    }

    impl P<'_> {
        fn peek(&self) -> Option<&str> {
            self.t.get(self.i).map(String::as_str)
        }
        fn next(&mut self) -> Option<String> {
            let t = self.t.get(self.i).cloned();
            self.i += 1;
            t
        }
        fn expect(&mut self, s: &str) -> Result<(), String> {
            match self.next() {
                Some(t) if t == s => Ok(()),
                other => Err(format!("expected '{s}', found {other:?}")),
            }
        }
        fn sum(&mut self) -> Result<V, String> {
            let mut v = self.term()?;
            while let Some(op) = self
                .peek()
                .filter(|t| *t == "+" || *t == "-")
                .map(str::to_string)
            {
                self.i += 1;
                v = bin(v, self.term()?, &op);
            }
            Ok(v)
        }
        fn term(&mut self) -> Result<V, String> {
            let mut v = self.atom()?;
            while let Some(op) = self
                .peek()
                .filter(|t| *t == "*" || *t == "/")
                .map(str::to_string)
            {
                self.i += 1;
                v = bin(v, self.atom()?, &op);
            }
            Ok(v)
        }
        // Every recursion in this grammar passes through here.
        fn atom(&mut self) -> Result<V, String> {
            if self.nesting == 64 {
                return Err("the expression is nested too deeply".into());
            }
            self.nesting += 1;
            let out = self.value();
            self.nesting -= 1;
            out
        }
        fn value(&mut self) -> Result<V, String> {
            let t = self.next().ok_or("unexpected end of expression")?;
            if t == "(" {
                let v = self.sum()?;
                self.expect(")")?;
                return Ok(v);
            }
            if t == "-" {
                return Ok(bin(V::Num(0.0), self.atom()?, "-"));
            }
            if let Ok(n) = t.parse::<f64>() {
                return Ok(V::Num(n));
            }
            if self.peek() == Some("(") {
                self.i += 1;
                let mut args: Vec<Series> = vec![];
                while self.peek() != Some(")") {
                    if self.peek() == Some("METRICS") {
                        self.i += 1;
                        self.expect("(")?;
                        self.expect(")")?;
                        args.extend(self.env.values().cloned());
                    } else {
                        match self.sum()? {
                            V::S(s) => args.push(s),
                            V::Num(_) => return Err(format!("{t} takes time series")),
                        }
                    }
                    if self.peek() == Some(",") {
                        self.i += 1;
                    }
                }
                self.expect(")")?;
                return agg(&t, &args).map(V::S);
            }
            self.env
                .get(&t)
                .cloned()
                .map(V::S)
                .ok_or_else(|| format!("unknown id '{t}'"))
        }
    }

    fn agg(f: &str, args: &[Series]) -> Result<Series, String> {
        let mut by: BTreeMap<i64, Vec<f64>> = BTreeMap::new();
        for s in args {
            for (t, v) in s {
                by.entry(*t).or_default().push(*v);
            }
        }
        let pick = |v: &Vec<f64>| -> f64 {
            match f {
                "SUM" => v.iter().sum(),
                "AVG" => v.iter().sum::<f64>() / v.len() as f64,
                "MIN" => v.iter().copied().fold(f64::INFINITY, f64::min),
                _ => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            }
        };
        if !matches!(f, "SUM" | "AVG" | "MIN" | "MAX") {
            return Err(format!("unsupported function {f}"));
        }
        Ok(by.iter().map(|(t, v)| (*t, pick(v))).collect())
    }

    pub(crate) fn eval(src: &str, env: &BTreeMap<String, Series>) -> Result<Series, String> {
        // The documented length limit of a metric math expression.
        if src.len() > 2048 {
            return Err("the expression is longer than 2048 characters".into());
        }
        let mut p = P {
            t: lex(src)?,
            i: 0,
            nesting: 0,
            env,
        };
        let v = p.sum()?;
        if p.i != p.t.len() {
            return Err("unexpected trailing input".into());
        }
        match v {
            V::S(s) => Ok(s),
            V::Num(_) => Err("the expression must return a time series".into()),
        }
    }

    #[cfg(test)]
    #[allow(clippy::unwrap_used)]
    mod tests {
        use super::*;

        #[test]
        fn math() {
            let env: BTreeMap<String, Series> = [
                ("a".to_string(), [(0, 2.0), (60, 4.0)].into()),
                ("b".to_string(), [(0, 1.0), (60, 3.0)].into()),
            ]
            .into();
            assert_eq!(
                eval("(a + b) * 2", &env).unwrap(),
                [(0, 6.0), (60, 14.0)].into()
            );
            assert_eq!(
                eval("SUM(METRICS())", &env).unwrap(),
                [(0, 3.0), (60, 7.0)].into()
            );
            assert_eq!(
                eval("MAX(a, b) / 2", &env).unwrap(),
                [(0, 1.0), (60, 2.0)].into()
            );
            assert!(eval("c", &env).is_err());
            assert!(eval("1 + 2", &env).is_err());
            let deep = format!("{}a{}", "(".repeat(900), ")".repeat(900));
            assert!(eval(&deep, &env).is_err());
            assert!(eval(&format!("{}a", "-".repeat(2000)), &env).is_err());
        }
    }
}
