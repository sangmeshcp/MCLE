use crate::Monitoring;
use mcle_cloud_gcp::telemetry;
use mcle_engine_telemetry::{Bucket, MetricId, MetricInfo, Sample};
use mcle_sdk::util::percent_decode;
use mcle_sdk::{error::ErrorKind, CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

const MAX_PAGE: usize = 100_000;

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg)
}

fn ms_of(ts: &str) -> Option<i64> {
    OffsetDateTime::parse(ts, &Rfc3339)
        .ok()
        .map(|t| (t.unix_timestamp_nanos() / 1_000_000) as i64)
}

fn iso(ms: i64) -> String {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| t.format(&Rfc3339).ok())
        .unwrap_or_default()
}

/// `"60s"` or `"1.5s"` → milliseconds.
fn duration_ms(s: &str) -> Option<i64> {
    s.strip_suffix('s')?
        .parse::<f64>()
        .ok()
        .map(|x| (x * 1000.0) as i64)
}

const USER_PREFIXES: [&str; 3] = [
    "custom.googleapis.com/",
    "external.googleapis.com/",
    "workload.googleapis.com/",
];

pub(crate) const RESOURCES: &[(&str, &str, &[&str])] = &[
    ("global", "A global resource", &["project_id"]),
    (
        "gce_instance",
        "VM Instance",
        &["project_id", "instance_id", "zone"],
    ),
    (
        "k8s_container",
        "Kubernetes Container",
        &[
            "project_id",
            "location",
            "cluster_name",
            "namespace_name",
            "pod_name",
            "container_name",
        ],
    ),
    (
        "k8s_pod",
        "Kubernetes Pod",
        &[
            "project_id",
            "location",
            "cluster_name",
            "namespace_name",
            "pod_name",
        ],
    ),
    (
        "cloud_run_revision",
        "Cloud Run Revision",
        &[
            "project_id",
            "service_name",
            "revision_name",
            "location",
            "configuration_name",
        ],
    ),
    (
        "cloud_function",
        "Cloud Function",
        &["project_id", "function_name", "region"],
    ),
    (
        "generic_node",
        "Generic Node",
        &["project_id", "location", "namespace", "node_id"],
    ),
    (
        "generic_task",
        "Generic Task",
        &["project_id", "location", "namespace", "job", "task_id"],
    ),
];

// ----- filters: `metric.type = "x" AND resource.labels.zone = starts_with("us")`

#[derive(Debug, Clone)]
enum F {
    All,
    Cmp(String, bool, Want),
    And(Box<F>, Box<F>),
    Or(Box<F>, Box<F>),
    Not(Box<F>),
}

#[derive(Debug, Clone)]
enum Want {
    Eq(String),
    Starts(String),
    Ends(String),
    Has(String),
    OneOf(Vec<String>),
}

fn lex(s: &str) -> Result<Vec<String>, String> {
    let c: Vec<char> = s.chars().collect();
    let (mut out, mut i) = (vec![], 0);
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if "(),=".contains(ch) {
            out.push(ch.to_string());
            i += 1;
        } else if ch == '!' && c.get(i + 1) == Some(&'=') {
            out.push("!=".into());
            i += 2;
        } else if ch == '"' {
            let mut v = String::from("\"");
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' && i + 1 < c.len() {
                    i += 1;
                }
                v.push(c[i]);
                i += 1;
            }
            if i >= c.len() {
                return Err("unterminated string".into());
            }
            i += 1;
            out.push(v);
        } else {
            let st = i;
            while i < c.len() && !c[i].is_whitespace() && !"(),=!\"".contains(c[i]) {
                i += 1;
            }
            out.push(c[st..i].iter().collect());
        }
    }
    Ok(out)
}

struct P {
    t: Vec<String>,
    i: usize,
    nesting: usize,
}

/// `NOT` and parentheses inside one another; each costs a stack frame.
const MAX_NESTING: usize = 64;

impl P {
    fn peek(&self) -> Option<&str> {
        self.t.get(self.i).map(String::as_str)
    }
    fn next(&mut self) -> Result<String, String> {
        let t = self
            .t
            .get(self.i)
            .cloned()
            .ok_or("unexpected end of filter")?;
        self.i += 1;
        Ok(t)
    }
    fn expect(&mut self, s: &str) -> Result<(), String> {
        let t = self.next()?;
        if t == s {
            Ok(())
        } else {
            Err(format!("expected '{s}', found '{t}'"))
        }
    }
    fn or(&mut self) -> Result<F, String> {
        let mut terms = vec![self.and()?];
        while self.peek() == Some("OR") {
            self.i += 1;
            terms.push(self.and()?);
        }
        Ok(balanced(terms, F::Or))
    }
    fn and(&mut self) -> Result<F, String> {
        let mut terms = vec![self.unary()?];
        loop {
            match self.peek() {
                Some("AND") => self.i += 1,
                None | Some("OR") | Some(")") => return Ok(balanced(terms, F::And)),
                _ => {}
            }
            terms.push(self.unary()?);
        }
    }
    /// Every recursion in this grammar passes through here.
    fn unary(&mut self) -> Result<F, String> {
        if self.nesting == MAX_NESTING {
            return Err("the filter is nested too deeply".into());
        }
        self.nesting += 1;
        let out = self.primary();
        self.nesting -= 1;
        out
    }
    fn primary(&mut self) -> Result<F, String> {
        if self.peek() == Some("NOT") {
            self.i += 1;
            return Ok(F::Not(Box::new(self.unary()?)));
        }
        if self.peek() == Some("(") {
            self.i += 1;
            let f = self.or()?;
            self.expect(")")?;
            return Ok(f);
        }
        let field = self.next()?;
        let op = self.next()?;
        if op != "=" && op != "!=" {
            return Err(format!("unsupported operator '{op}'"));
        }
        let v = self.next()?;
        let want = if let Some(s) = v.strip_prefix('"') {
            Want::Eq(s.to_string())
        } else {
            self.expect("(")?;
            let mut args = vec![];
            while self.peek() != Some(")") {
                let a = self.next()?;
                args.push(a.trim_start_matches('"').to_string());
                if self.peek() == Some(",") {
                    self.i += 1;
                }
            }
            self.expect(")")?;
            let first = args.first().cloned().unwrap_or_default();
            match v.as_str() {
                "starts_with" => Want::Starts(first),
                "ends_with" => Want::Ends(first),
                "has_substring" => Want::Has(first),
                "one_of" => Want::OneOf(args),
                f => return Err(format!("unsupported function '{f}'")),
            }
        };
        Ok(F::Cmp(field, op == "=", want))
    }
}

/// Joins an `AND` or `OR` chain into a tree of logarithmic height, keeping the order, so that a
/// long chain can be evaluated and dropped without deep recursion.
fn balanced(mut terms: Vec<F>, join: fn(Box<F>, Box<F>) -> F) -> F {
    let right = terms.split_off(terms.len().div_ceil(2));
    let left = match terms.len() {
        1 => terms.remove(0),
        _ => balanced(terms, join),
    };
    if right.is_empty() {
        left
    } else {
        join(Box::new(left), Box::new(balanced(right, join)))
    }
}

fn parse(src: &str) -> Result<F, String> {
    if src.trim().is_empty() {
        return Ok(F::All);
    }
    let mut p = P {
        t: lex(src)?,
        i: 0,
        nesting: 0,
    };
    let f = p.or()?;
    if p.i != p.t.len() {
        return Err(format!("unexpected '{}'", p.t[p.i]));
    }
    Ok(f)
}

/// The value of a filter or group-by field for a series.
fn field(id: &MetricId, project: &str, f: &str) -> Option<String> {
    let label = |prefix: &str, rest: &str| id.dims.get(&format!("{prefix}.{rest}")).cloned();
    match f {
        "metric.type" => Some(id.name.clone()),
        "resource.type" => id.dims.get("resource").cloned(),
        "project" | "resource.labels.project_id" | "resource.label.project_id" => {
            label("resource", "project_id").or_else(|| Some(project.to_string()))
        }
        _ => {
            for (p, k) in [
                ("metric.labels.", "metric"),
                ("metric.label.", "metric"),
                ("resource.labels.", "resource"),
                ("resource.label.", "resource"),
            ] {
                if let Some(rest) = f.strip_prefix(p) {
                    return label(k, rest);
                }
            }
            None
        }
    }
}

fn eval(f: &F, id: &MetricId, project: &str) -> bool {
    match f {
        F::All => true,
        F::And(a, b) => eval(a, id, project) && eval(b, id, project),
        F::Or(a, b) => eval(a, id, project) || eval(b, id, project),
        F::Not(a) => !eval(a, id, project),
        F::Cmp(name, eq, want) => {
            let v = field(id, project, name).unwrap_or_default();
            let hit = match want {
                Want::Eq(s) => v == *s,
                Want::Starts(s) => v.starts_with(s.as_str()),
                Want::Ends(s) => v.ends_with(s.as_str()),
                Want::Has(s) => v.contains(s.as_str()),
                Want::OneOf(a) => a.contains(&v),
            };
            hit == *eq
        }
    }
}

fn mentions_type(f: &F) -> bool {
    match f {
        F::Cmp(n, _, _) => n == "metric.type",
        F::And(a, b) => mentions_type(a) || mentions_type(b),
        F::Or(a, b) => mentions_type(a) && mentions_type(b),
        _ => false,
    }
}

// ----- descriptors

fn value_type(v: &Value) -> &'static str {
    let o = v.as_object();
    let has = |k: &str| o.is_some_and(|o| o.contains_key(k));
    if has("int64Value") {
        "INT64"
    } else if has("boolValue") {
        "BOOL"
    } else if has("distributionValue") {
        "DISTRIBUTION"
    } else if has("stringValue") {
        "STRING"
    } else {
        "DOUBLE"
    }
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn sample(t: i64, v: &Value) -> Result<Sample, CloudError> {
    if let Some(d) = v.get("distributionValue") {
        let count = number(&d["count"]).unwrap_or_default();
        let mean = number(&d["mean"]).unwrap_or_default();
        let (min, max) = (
            number(&d["range"]["min"]).unwrap_or(mean),
            number(&d["range"]["max"]).unwrap_or(mean),
        );
        return Ok(Sample::set(t, mean * count, count, min, max));
    }
    let x = v
        .get("doubleValue")
        .and_then(number)
        .or_else(|| v.get("int64Value").and_then(number))
        .or_else(|| {
            v.get("boolValue")
                .and_then(Value::as_bool)
                .map(|b| if b { 1.0 } else { 0.0 })
        })
        .ok_or_else(|| invalid("The point value must be a double, int64, bool or distribution."))?;
    Ok(Sample::value(t, x))
}

impl Monitoring {
    fn descriptor_key(project: &str, ty: &str) -> String {
        format!("projects/{project}/metricDescriptors/{ty}")
    }

    fn descriptor(&self, ctx: &RequestContext, project: &str, ty: &str) -> Option<Value> {
        self.descriptors
            .get(&ctx.sandbox, &Self::descriptor_key(project, ty))
    }

    fn inferred(project: &str, ty: &str) -> Value {
        json!({
            "name": Self::descriptor_key(project, ty), "type": ty,
            "metricKind": if ty.starts_with("logging.googleapis.com/user/") { "DELTA" } else { "GAUGE" },
            "valueType": if ty.starts_with("logging.googleapis.com/user/") { "INT64" } else { "DOUBLE" },
            "unit": "1", "description": "", "displayName": ty.rsplit('/').next().unwrap_or(ty),
        })
    }

    pub(crate) fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let project = input.param("projectsId").unwrap_or_default().to_string();
        match op {
            "projects.metricDescriptors.create" => {
                let mut d = input.body.clone();
                let ty = d["type"].as_str().unwrap_or_default().to_string();
                if !USER_PREFIXES.iter().any(|p| ty.starts_with(p)) {
                    return Err(invalid(format!("Metric type {ty} must start with custom.googleapis.com/, external.googleapis.com/ or workload.googleapis.com/.")));
                }
                for (k, v) in [
                    ("metricKind", "GAUGE"),
                    ("valueType", "DOUBLE"),
                    ("unit", "1"),
                ] {
                    if d.get(k).is_none_or(|x| {
                        x.is_null()
                            || x == "METRIC_KIND_UNSPECIFIED"
                            || x == "VALUE_TYPE_UNSPECIFIED"
                    }) {
                        d[k] = json!(v);
                    }
                }
                d["name"] = json!(Self::descriptor_key(&project, &ty));
                self.descriptors
                    .put(&ctx.sandbox, &Self::descriptor_key(&project, &ty), &d)?;
                Ok(d)
            }
            "projects.metricDescriptors.get" | "projects.metricDescriptors.delete" => {
                let ty = percent_decode(input.param("metricDescriptorsId").unwrap_or_default());
                let key = Self::descriptor_key(&project, &ty);
                if op.ends_with("delete") {
                    return self
                        .descriptors
                        .delete(&ctx.sandbox, &key)
                        .map(|_| json!({}))
                        .ok_or_else(|| {
                            CloudError::new(
                                ErrorKind::NotFound,
                                format!("Could not find descriptor for metric '{ty}'."),
                            )
                        });
                }
                self.descriptor(ctx, &project, &ty)
                    .or_else(|| {
                        self.series(ctx, &project, &F::All)
                            .iter()
                            .find(|m| m.id.name == ty)
                            .map(|_| Self::inferred(&project, &ty))
                    })
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::NotFound,
                            format!("Could not find descriptor for metric '{ty}'."),
                        )
                    })
            }
            "projects.metricDescriptors.list" => {
                let f = parse(input.query("filter").unwrap_or_default())
                    .map_err(|m| invalid(format!("Invalid filter: {m}")))?;
                let mut by: BTreeMap<String, Value> = BTreeMap::new();
                for m in self.series(ctx, &project, &F::All) {
                    by.entry(m.id.name.clone())
                        .or_insert_with(|| Self::inferred(&project, &m.id.name));
                }
                for (_, d) in self.descriptors.list(
                    &ctx.sandbox,
                    &format!("projects/{project}/metricDescriptors/"),
                ) {
                    by.insert(d["type"].as_str().unwrap_or_default().to_string(), d);
                }
                let all: Vec<Value> = by
                    .into_values()
                    .filter(|d| {
                        let id = MetricId {
                            namespace: String::new(),
                            name: d["type"].as_str().unwrap_or_default().into(),
                            dims: BTreeMap::new(),
                        };
                        eval(&f, &id, &project)
                    })
                    .collect();
                Ok(paged(all, "metricDescriptors", input)?)
            }
            "projects.monitoredResourceDescriptors.list" => {
                let all: Vec<Value> = RESOURCES
                    .iter()
                    .map(|r| resource_descriptor(&project, r))
                    .collect();
                Ok(paged(all, "resourceDescriptors", input)?)
            }
            "projects.monitoredResourceDescriptors.get" => {
                let ty = input
                    .param("monitoredResourceDescriptorsId")
                    .unwrap_or_default();
                RESOURCES
                    .iter()
                    .find(|r| r.0 == ty)
                    .map(|r| resource_descriptor(&project, r))
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::NotFound,
                            format!("The monitored resource descriptor {ty} does not exist."),
                        )
                    })
            }
            "projects.timeSeries.create" => self.create(ctx, &project, &input.body),
            "projects.timeSeries.list" => self.list(ctx, &project, input),
            other => Err(CloudError::not_implemented("monitoring", other)),
        }
    }

    fn series(&self, ctx: &RequestContext, project: &str, f: &F) -> Vec<MetricInfo> {
        let ns = telemetry::namespace(project);
        self.telemetry
            .metrics(&ctx.sandbox, &|m| m.namespace == ns && eval(f, m, project))
    }

    fn create(&self, ctx: &RequestContext, project: &str, b: &Value) -> Result<Value, CloudError> {
        let all = b["timeSeries"].as_array().cloned().unwrap_or_default();
        if all.is_empty() || all.len() > 200 {
            return Err(invalid(
                "A request must contain between 1 and 200 time series.",
            ));
        }
        let mut writes = vec![];
        for (i, ts) in all.iter().enumerate() {
            let ty = ts["metric"]["type"].as_str().unwrap_or_default();
            if ty.is_empty() {
                return Err(invalid(format!(
                    "Field timeSeries[{i}].metric.type is required."
                )));
            }
            let points = ts["points"].as_array().cloned().unwrap_or_default();
            if points.len() != 1 {
                return Err(invalid(format!(
                    "Field timeSeries[{i}].points must contain exactly one point."
                )));
            }
            let p = &points[0];
            let end = p["interval"]["endTime"]
                .as_str()
                .and_then(ms_of)
                .ok_or_else(|| {
                    invalid(format!(
                        "Field timeSeries[{i}].points[0].interval.endTime is required."
                    ))
                })?;
            let vt = value_type(&p["value"]);
            match self.descriptor(ctx, project, ty) {
                Some(d)
                    if d["valueType"] != vt && !(d["valueType"] == "DOUBLE" && vt == "INT64") =>
                {
                    return Err(invalid(format!(
                        "Value type for metric {ty} must be {}, but is {vt}.",
                        d["valueType"].as_str().unwrap_or_default()
                    )));
                }
                Some(_) => {}
                None if USER_PREFIXES.iter().any(|p| ty.starts_with(p)) => {
                    let kind = ts["metricKind"]
                        .as_str()
                        .filter(|k| *k != "METRIC_KIND_UNSPECIFIED")
                        .unwrap_or("GAUGE");
                    let mut d = Self::inferred(project, ty);
                    d["metricKind"] = json!(kind);
                    d["valueType"] = json!(vt);
                    let labels: Vec<Value> = ts["metric"]["labels"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(k, _)| json!({"key": k, "valueType": "STRING"}))
                        .collect();
                    d["labels"] = json!(labels);
                    self.descriptors
                        .put(&ctx.sandbox, &Self::descriptor_key(project, ty), &d)?;
                }
                None => {
                    return Err(invalid(format!(
                        "Metric type {ty} cannot be written by clients."
                    )))
                }
            }
            let resource = if ts["resource"].is_object() {
                ts["resource"].clone()
            } else {
                json!({"type": "global"})
            };
            writes.push((
                telemetry::series_id(project, &ts["metric"], &resource),
                sample(end, &p["value"])?,
                ts["unit"].as_str().map(str::to_string),
            ));
        }
        for (id, s, unit) in writes {
            self.telemetry
                .put_metric(&ctx.sandbox, &id, unit.as_deref(), vec![s])?;
        }
        Ok(json!({}))
    }

    fn list(
        &self,
        ctx: &RequestContext,
        project: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let f = parse(input.query("filter").unwrap_or_default())
            .map_err(|m| invalid(format!("Invalid filter: {m}")))?;
        if !mentions_type(&f) {
            return Err(invalid(
                "The filter must name a metric type (metric.type = \"...\").",
            ));
        }
        let end = input
            .query("interval.endTime")
            .and_then(ms_of)
            .ok_or_else(|| invalid("Field interval.endTime is required."))?;
        let start = input
            .query("interval.startTime")
            .and_then(ms_of)
            .unwrap_or(end);
        let aligner = input
            .query("aggregation.perSeriesAligner")
            .unwrap_or("ALIGN_NONE");
        let reducer = input
            .query("aggregation.crossSeriesReducer")
            .unwrap_or("REDUCE_NONE");
        let period = input
            .query("aggregation.alignmentPeriod")
            .and_then(duration_ms);
        let groups: Vec<&str> = input
            .query
            .iter()
            .filter(|(k, _)| k == "aggregation.groupByFields")
            .map(|(_, v)| v.as_str())
            .collect();
        if aligner != "ALIGN_NONE" && period.is_none_or(|p| p < 1000) {
            return Err(invalid(
                "The alignment period must be at least 1s when an aligner is set.",
            ));
        }
        if reducer != "REDUCE_NONE" && aligner == "ALIGN_NONE" {
            return Err(invalid(
                "A cross-series reducer requires a per-series aligner.",
            ));
        }
        let headers = input.query("view") == Some("HEADERS");
        let mut out: Vec<Series> = vec![];
        for m in self.series(ctx, project, &f) {
            let d = self
                .descriptor(ctx, project, &m.id.name)
                .unwrap_or_else(|| Self::inferred(project, &m.id.name));
            let kind = d["metricKind"].as_str().unwrap_or("GAUGE").to_string();
            let mut vt = d["valueType"].as_str().unwrap_or("DOUBLE").to_string();
            let points: BTreeMap<i64, (i64, f64)> = match period {
                Some(p) if aligner != "ALIGN_NONE" => {
                    // Periods end at the requested end time, and each excludes its start.
                    let periods = ((end - start).max(1) as u64).div_ceil(p as u64) as i64;
                    let first = end - periods * p;
                    let (stat, scale) = aligner_stat(aligner, p)
                        .ok_or_else(|| invalid(format!("Unsupported aligner {aligner}.")))?;
                    vt = match aligner {
                        "ALIGN_COUNT" => "INT64".into(),
                        "ALIGN_SUM" | "ALIGN_MIN" | "ALIGN_MAX" | "ALIGN_DELTA" => vt,
                        _ => "DOUBLE".into(),
                    };
                    self.telemetry
                        .buckets(&ctx.sandbox, &m.id, first + 1, end + 1, p)
                        .iter()
                        .filter_map(|b: &Bucket| {
                            b.stat(stat)
                                .map(|v| (b.start_ms - 1 + p, (b.start_ms - 1, v * scale)))
                        })
                        .collect()
                }
                _ => self
                    .telemetry
                    .buckets(&ctx.sandbox, &m.id, start, end + 1, 1)
                    .iter()
                    .filter_map(|b| {
                        let v = if b.count == 1.0 {
                            Some(b.sum)
                        } else {
                            b.stat("Average")
                        }?;
                        let st = if kind == "GAUGE" {
                            b.start_ms
                        } else {
                            start.min(b.start_ms)
                        };
                        Some((b.start_ms, (st, v)))
                    })
                    .collect(),
            };
            if !points.is_empty() {
                out.push((m.id, kind, vt, points));
            }
        }
        if reducer != "REDUCE_NONE" {
            out = reduce(out, reducer, &groups, project)?;
        }
        let series: Vec<Value> = out
            .into_iter()
            .map(|(id, kind, vt, points)| {
                let (metric, resource) = telemetry::series_parts(&id);
                let pts: Vec<Value> = if headers {
                    vec![]
                } else {
                    points
                        .iter()
                        .rev()
                        .map(|(end, (st, v))| {
                            let value = match vt.as_str() {
                                "INT64" => json!({"int64Value": (v.round() as i64).to_string()}),
                                "BOOL" => json!({"boolValue": *v != 0.0}),
                                _ => json!({"doubleValue": v}),
                            };
                            json!({"interval": {"startTime": iso(*st), "endTime": iso(*end)}, "value": value})
                        })
                        .collect()
                };
                let mut ts = json!({"metric": metric, "resource": resource, "metricKind": kind, "valueType": vt, "points": pts});
                if let Some(m) = ts["resource"]["labels"].as_object_mut() {
                    m.entry("project_id").or_insert(json!(project));
                }
                ts
            })
            .collect();
        paged(series, "timeSeries", input)
    }
}

/// The bucket statistic and multiplier of a per-series aligner.
fn aligner_stat(a: &str, period_ms: i64) -> Option<(&'static str, f64)> {
    Some(match a {
        "ALIGN_MEAN" => ("Average", 1.0),
        "ALIGN_SUM" | "ALIGN_DELTA" => ("Sum", 1.0),
        "ALIGN_MIN" => ("Minimum", 1.0),
        "ALIGN_MAX" | "ALIGN_NEXT_OLDER" => ("Maximum", 1.0),
        "ALIGN_COUNT" => ("SampleCount", 1.0),
        "ALIGN_RATE" => ("Sum", 1000.0 / period_ms as f64),
        "ALIGN_PERCENTILE_99" => ("p99", 1.0),
        "ALIGN_PERCENTILE_95" => ("p95", 1.0),
        "ALIGN_PERCENTILE_50" => ("p50", 1.0),
        "ALIGN_PERCENTILE_05" => ("p5", 1.0),
        _ => return None,
    })
}

type Series = (MetricId, String, String, BTreeMap<i64, (i64, f64)>);

fn reduce(
    all: Vec<Series>,
    reducer: &str,
    groups: &[&str],
    project: &str,
) -> Result<Vec<Series>, CloudError> {
    let mut by: BTreeMap<Vec<Option<String>>, Vec<Series>> = BTreeMap::new();
    for s in all {
        let key = groups.iter().map(|g| field(&s.0, project, g)).collect();
        by.entry(key).or_default().push(s);
    }
    let mut out = vec![];
    for (key, members) in by {
        let first = &members[0];
        let mut dims = BTreeMap::new();
        for (g, v) in groups.iter().zip(&key) {
            let Some(v) = v else { continue };
            let k = g
                .replace("metric.labels.", "metric.")
                .replace("metric.label.", "metric.")
                .replace("resource.labels.", "resource.")
                .replace("resource.label.", "resource.");
            dims.insert(
                if *g == "resource.type" {
                    "resource".into()
                } else {
                    k
                },
                v.clone(),
            );
        }
        let id = MetricId {
            namespace: first.0.namespace.clone(),
            name: first.0.name.clone(),
            dims,
        };
        let mut at: BTreeMap<i64, (i64, Vec<f64>)> = BTreeMap::new();
        for s in &members {
            for (end, (st, v)) in &s.3 {
                at.entry(*end).or_insert((*st, vec![])).1.push(*v);
            }
        }
        let vt = if reducer == "REDUCE_COUNT" {
            "INT64".to_string()
        } else if reducer == "REDUCE_MEAN" {
            "DOUBLE".into()
        } else {
            first.2.clone()
        };
        let points = at
            .into_iter()
            .map(|(end, (st, v))| {
                let x = match reducer {
                    "REDUCE_SUM" => v.iter().sum(),
                    "REDUCE_MEAN" => v.iter().sum::<f64>() / v.len() as f64,
                    "REDUCE_MIN" => v.iter().copied().fold(f64::INFINITY, f64::min),
                    "REDUCE_MAX" => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    "REDUCE_COUNT" => v.len() as f64,
                    _ => return Err(invalid(format!("Unsupported reducer {reducer}."))),
                };
                Ok((end, (st, x)))
            })
            .collect::<Result<_, CloudError>>()?;
        out.push((id, first.1.clone(), vt, points));
    }
    Ok(out)
}

fn resource_descriptor(project: &str, r: &(&str, &str, &[&str])) -> Value {
    let labels: Vec<Value> =
        r.2.iter()
            .map(|l| json!({"key": l, "valueType": "STRING"}))
            .collect();
    json!({
        "name": format!("projects/{project}/monitoredResourceDescriptors/{}", r.0),
        "type": r.0, "displayName": r.1, "description": r.1, "labels": labels,
        "launchStage": "GA",
    })
}

fn paged(all: Vec<Value>, field: &str, input: &OpInput) -> Result<Value, CloudError> {
    let size = input
        .query("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(MAX_PAGE)
        .min(MAX_PAGE);
    let at = match input.query("pageToken") {
        Some(t) if !t.is_empty() => t.parse().map_err(|_| invalid("Invalid page token."))?,
        _ => 0usize,
    };
    let mut out = Map::new();
    out.insert(
        field.into(),
        json!(all.iter().skip(at).take(size).collect::<Vec<_>>()),
    );
    if at + size < all.len() {
        out.insert("nextPageToken".into(), json!((at + size).to_string()));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let id = telemetry::series_id(
            "p",
            &json!({"type": "custom.googleapis.com/a/b", "labels": {"env": "dev"}}),
            &json!({"type": "gce_instance", "labels": {"zone": "us-a"}}),
        );
        let m = |s: &str| eval(&parse(s).unwrap(), &id, "p");
        assert!(m(r#"metric.type = "custom.googleapis.com/a/b""#));
        assert!(m(
            r#"metric.type = starts_with("custom.googleapis.com/") AND resource.labels.zone = "us-a""#
        ));
        assert!(m(
            r#"metric.label.env = one_of("dev", "prod") resource.type = "gce_instance""#
        ));
        assert!(!m(r#"metric.labels.env != "dev""#));
        assert!(m(r#"NOT (resource.type = "global" OR project = "q")"#));
        assert!(!mentions_type(
            &parse(r#"resource.type = "global""#).unwrap()
        ));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod depth_tests {
    #[test]
    fn deeply_nested_filters_are_refused() {
        for open in ["NOT ", "("] {
            assert!(super::parse(&format!("{}a = \"b\"", open.repeat(100_000))).is_err());
        }
        let parens = format!("{}a = \"b\"{}", "(".repeat(63), ")".repeat(63));
        assert!(super::parse(&parens).is_ok());
        let chain = vec!["a = \"b\""; 20_000].join(" AND ");
        assert!(super::parse(&chain).is_ok());
    }
}
