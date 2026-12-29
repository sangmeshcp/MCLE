#![forbid(unsafe_code)]
//! Telemetry shared by every observability facade: log events in streams grouped by name,
//! metric series with per-period statistics and alarm evaluation, and trace spans. Query
//! languages (filter patterns, logging filters, KQL) belong to facades, which pass predicates.
//! Everything ingested is also exported over OTLP when an endpoint is installed.

mod alarm;
pub mod otlp;

pub use alarm::{Comparison, Evaluation, Missing, Rule, State};

use mcle_sdk::{CloudError, Host, SandboxId, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex;

const STREAMS: &str = "telemetry-logs";
const GROUPS: &str = "telemetry-log-groups";
const SERIES: &str = "telemetry-metrics";
const TRACES: &str = "telemetry-traces";
/// Metric samples older than this are dropped.
const METRIC_RETENTION_MS: i64 = 15 * 86_400_000;
/// Raw values kept per sample for percentiles.
const MAX_VALUES: usize = 10_000;

static WRITE: Mutex<()> = Mutex::new(());

/// Separates a log group's scope (an account and region, a project) from its name:
/// `scope\u{1e}name`. Exporters report the name as the service.
pub const SCOPE: char = '\u{1e}';

fn sep(group: &str) -> String {
    format!("{group}\u{1f}")
}

// ---------------------------------------------------------------------------------------------
// Logs

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewEvent {
    pub time_ms: i64,
    pub message: String,
    /// Structured fields kept with the event (severity, labels, a JSON payload).
    pub fields: Value,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Position in its stream, in arrival order.
    pub seq: u64,
    pub time_ms: i64,
    pub ingested_ms: i64,
    pub message: String,
    #[serde(default)]
    pub fields: Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Stream {
    created_ms: i64,
    next: u64,
    events: Vec<Event>,
    #[serde(default)]
    meta: Value,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct GroupConfig {
    retention_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamInfo {
    pub name: String,
    pub created_ms: i64,
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    pub last_ingested_ms: Option<i64>,
    pub bytes: u64,
    pub count: usize,
    pub meta: Value,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Range {
    /// Inclusive, in epoch milliseconds.
    pub start_ms: Option<i64>,
    /// Exclusive.
    pub end_ms: Option<i64>,
}

impl Range {
    fn contains(&self, t: i64) -> bool {
        self.start_ms.is_none_or(|s| t >= s) && self.end_ms.is_none_or(|e| t < e)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LogError {
    NoSuchStream,
    Store(String),
}

impl From<CloudError> for LogError {
    fn from(e: CloudError) -> Self {
        LogError::Store(e.message)
    }
}

// ---------------------------------------------------------------------------------------------
// Metrics

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MetricId {
    pub namespace: String,
    pub name: String,
    pub dims: BTreeMap<String, String>,
}

impl MetricId {
    fn key(&self) -> String {
        let dims: Vec<String> = self
            .dims
            .iter()
            .map(|(k, v)| format!("{k}\u{2}{v}"))
            .collect();
        format!(
            "{}\u{1f}{}\u{1f}{}",
            self.namespace,
            self.name,
            dims.join("\u{3}")
        )
    }
}

/// Values observed at one time: a single value, or a statistic set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub time_ms: i64,
    pub sum: f64,
    pub count: f64,
    pub min: f64,
    pub max: f64,
    /// Individual values, for percentiles; empty for statistic sets.
    #[serde(default)]
    pub values: Vec<f64>,
}

impl Sample {
    pub fn value(time_ms: i64, v: f64) -> Self {
        Sample {
            time_ms,
            sum: v,
            count: 1.0,
            min: v,
            max: v,
            values: vec![v],
        }
    }

    pub fn set(time_ms: i64, sum: f64, count: f64, min: f64, max: f64) -> Self {
        Sample {
            time_ms,
            sum,
            count,
            min,
            max,
            values: vec![],
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Series {
    id: MetricId,
    unit: Option<String>,
    samples: Vec<Sample>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MetricInfo {
    pub id: MetricId,
    pub unit: Option<String>,
    pub last_ms: Option<i64>,
}

/// The samples of one period.
#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    pub start_ms: i64,
    pub sum: f64,
    pub count: f64,
    pub min: f64,
    pub max: f64,
    pub values: Vec<f64>,
}

impl Bucket {
    /// `Sum`, `Average`, `Minimum`, `Maximum`, `SampleCount` or a percentile `pNN[.N]`.
    pub fn stat(&self, name: &str) -> Option<f64> {
        if self.count <= 0.0 {
            return None;
        }
        Some(match name {
            "Sum" | "sum" => self.sum,
            "Average" | "avg" | "mean" => self.sum / self.count,
            "Minimum" | "min" => self.min,
            "Maximum" | "max" => self.max,
            "SampleCount" | "count" => self.count,
            p => {
                let q: f64 = p.strip_prefix('p')?.parse().ok()?;
                if self.values.is_empty() || !(0.0..=100.0).contains(&q) {
                    return None;
                }
                let mut v = self.values.clone();
                v.sort_by(f64::total_cmp);
                let rank = ((q / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
                v[rank.min(v.len()) - 1]
            }
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Traces

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Span {
    /// 32 lowercase hex digits.
    pub trace_id: String,
    /// 16 lowercase hex digits.
    pub span_id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub service: String,
    /// `server`, `client`, `internal`, `producer` or `consumer`.
    #[serde(default)]
    pub kind: String,
    pub start_ns: i64,
    pub end_ns: i64,
    #[serde(default)]
    pub attributes: Value,
    /// True when the span failed.
    #[serde(default)]
    pub error: bool,
    /// The facade's own document for the span.
    #[serde(default)]
    pub meta: Value,
}

pub struct Telemetry {
    streams: Store<Stream>,
    groups: Store<GroupConfig>,
    series: Store<Series>,
    traces: Store<Vec<Span>>,
    host: Host,
}

impl Telemetry {
    pub fn new(host: &Host) -> Self {
        Telemetry {
            streams: Store::new(host.state.clone(), STREAMS),
            groups: Store::new(host.state.clone(), GROUPS),
            series: Store::new(host.state.clone(), SERIES),
            traces: Store::new(host.state.clone(), TRACES),
            host: host.clone(),
        }
    }

    pub fn now_ms(&self) -> i64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as i64
    }

    // ----- logs

    /// Keeps events of `group` for `retention_ms`; `None` keeps them forever.
    pub fn set_retention(
        &self,
        sb: &SandboxId,
        group: &str,
        retention_ms: Option<i64>,
    ) -> Result<(), CloudError> {
        self.groups.put(sb, group, &GroupConfig { retention_ms })
    }

    fn cutoff(&self, sb: &SandboxId, group: &str) -> Option<i64> {
        let r = self.groups.get(sb, group)?.retention_ms?;
        Some(self.now_ms() - r)
    }

    /// Creates an empty stream; false when it exists.
    pub fn create_stream(
        &self,
        sb: &SandboxId,
        group: &str,
        name: &str,
        meta: Value,
    ) -> Result<bool, CloudError> {
        let s = Stream {
            created_ms: self.now_ms(),
            meta,
            ..Default::default()
        };
        self.streams
            .insert_new(sb, &format!("{}{name}", sep(group)), &s)
    }

    pub fn stream_exists(&self, sb: &SandboxId, group: &str, name: &str) -> bool {
        self.streams
            .get(sb, &format!("{}{name}", sep(group)))
            .is_some()
    }

    pub fn delete_stream(&self, sb: &SandboxId, group: &str, name: &str) -> bool {
        let _g = WRITE.lock();
        self.streams
            .delete(sb, &format!("{}{name}", sep(group)))
            .is_some()
    }

    /// Removes every stream of `group` and its settings.
    pub fn delete_group(&self, sb: &SandboxId, group: &str) {
        let _g = WRITE.lock();
        for (k, _) in self.streams.list(sb, &sep(group)) {
            self.streams.delete(sb, &k);
        }
        self.groups.delete(sb, group);
    }

    /// Streams of `group`, by name.
    pub fn streams(&self, sb: &SandboxId, group: &str) -> Vec<StreamInfo> {
        let p = sep(group);
        let cutoff = self.cutoff(sb, group);
        let mut out: Vec<StreamInfo> = self
            .streams
            .list(sb, &p)
            .into_iter()
            .map(|(k, s)| {
                let live: Vec<&Event> = s
                    .events
                    .iter()
                    .filter(|e| cutoff.is_none_or(|c| e.time_ms >= c))
                    .collect();
                StreamInfo {
                    name: k[p.len()..].to_string(),
                    created_ms: s.created_ms,
                    first_ms: live.iter().map(|e| e.time_ms).min(),
                    last_ms: live.iter().map(|e| e.time_ms).max(),
                    last_ingested_ms: live.iter().map(|e| e.ingested_ms).max(),
                    bytes: live.iter().map(|e| e.message.len() as u64).sum(),
                    count: live.len(),
                    meta: s.meta,
                }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Names of every group with streams.
    pub fn groups(&self, sb: &SandboxId) -> Vec<String> {
        let mut g: Vec<String> = self
            .streams
            .list(sb, "")
            .into_iter()
            .filter_map(|(k, _)| k.split_once('\u{1f}').map(|(g, _)| g.to_string()))
            .collect();
        g.dedup();
        g
    }

    /// Appends events to a stream, creating it when `create` is set. Returns the stored events.
    pub fn append(
        &self,
        sb: &SandboxId,
        group: &str,
        name: &str,
        events: Vec<NewEvent>,
        create: bool,
    ) -> Result<Vec<Event>, LogError> {
        let stored = {
            let _g = WRITE.lock();
            let key = format!("{}{name}", sep(group));
            let now = self.now_ms();
            let mut s = match self.streams.get(sb, &key) {
                Some(s) => s,
                None if create => Stream {
                    created_ms: now,
                    ..Default::default()
                },
                None => return Err(LogError::NoSuchStream),
            };
            let cutoff = self.cutoff(sb, group);
            s.events.retain(|e| cutoff.is_none_or(|c| e.time_ms >= c));
            let mut stored = Vec::with_capacity(events.len());
            for e in events {
                let ev = Event {
                    seq: s.next,
                    time_ms: e.time_ms,
                    ingested_ms: now,
                    message: e.message,
                    fields: e.fields,
                };
                s.next += 1;
                stored.push(ev.clone());
                s.events.push(ev);
            }
            self.streams.put(sb, &key, &s)?;
            stored
        };
        otlp::logs(group, name, &stored);
        Ok(stored)
    }

    /// Events of a stream in `range`, oldest first.
    pub fn read(
        &self,
        sb: &SandboxId,
        group: &str,
        name: &str,
        range: Range,
    ) -> Result<Vec<Event>, LogError> {
        let s = self
            .streams
            .get(sb, &format!("{}{name}", sep(group)))
            .ok_or(LogError::NoSuchStream)?;
        let cutoff = self.cutoff(sb, group);
        let mut out: Vec<Event> = s
            .events
            .into_iter()
            .filter(|e| range.contains(e.time_ms) && cutoff.is_none_or(|c| e.time_ms >= c))
            .collect();
        out.sort_by_key(|e| (e.time_ms, e.seq));
        Ok(out)
    }

    /// Events of the groups and streams `want` accepts, in `range`, that `keep` accepts:
    /// `(group, stream, event)` ordered by time.
    pub fn search(
        &self,
        sb: &SandboxId,
        want: &dyn Fn(&str, &str) -> bool,
        range: Range,
        keep: &dyn Fn(&Event) -> bool,
    ) -> Vec<(String, String, Event)> {
        let mut cutoffs: BTreeMap<String, Option<i64>> = BTreeMap::new();
        let mut out = Vec::new();
        for (k, s) in self.streams.list(sb, "") {
            let Some((group, name)) = k.split_once('\u{1f}') else {
                continue;
            };
            if !want(group, name) {
                continue;
            }
            let cutoff = *cutoffs
                .entry(group.to_string())
                .or_insert_with(|| self.cutoff(sb, group));
            for e in s.events {
                if range.contains(e.time_ms) && cutoff.is_none_or(|c| e.time_ms >= c) && keep(&e) {
                    out.push((group.to_string(), name.to_string(), e));
                }
            }
        }
        out.sort_by(|a, b| {
            (a.2.time_ms, &a.0, &a.1, a.2.seq).cmp(&(b.2.time_ms, &b.0, &b.1, b.2.seq))
        });
        out
    }

    // ----- metrics

    /// Adds samples to a series, creating it.
    pub fn put_metric(
        &self,
        sb: &SandboxId,
        id: &MetricId,
        unit: Option<&str>,
        samples: Vec<Sample>,
    ) -> Result<(), CloudError> {
        {
            let _g = WRITE.lock();
            let key = id.key();
            let mut s = self.series.get(sb, &key).unwrap_or_else(|| Series {
                id: id.clone(),
                unit: None,
                samples: vec![],
            });
            if let Some(u) = unit.filter(|u| !u.is_empty() && *u != "None") {
                s.unit = Some(u.to_string());
            }
            let cutoff = self.now_ms() - METRIC_RETENTION_MS;
            s.samples.retain(|x| x.time_ms >= cutoff);
            s.samples.extend(samples.iter().cloned());
            self.series.put(sb, &key, &s)?;
        }
        otlp::metric(id, unit, &samples);
        Ok(())
    }

    /// Series `keep` accepts.
    pub fn metrics(&self, sb: &SandboxId, keep: &dyn Fn(&MetricId) -> bool) -> Vec<MetricInfo> {
        let mut out: Vec<MetricInfo> = self
            .series
            .list(sb, "")
            .into_iter()
            .filter(|(_, s)| keep(&s.id))
            .map(|(_, s)| MetricInfo {
                last_ms: s.samples.iter().map(|x| x.time_ms).max(),
                id: s.id,
                unit: s.unit,
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Statistics of `id` per `period_ms` from `start_ms` up to `end_ms`; periods without samples
    /// are left out.
    pub fn buckets(
        &self,
        sb: &SandboxId,
        id: &MetricId,
        start_ms: i64,
        end_ms: i64,
        period_ms: i64,
    ) -> Vec<Bucket> {
        let Some(s) = self.series.get(sb, &id.key()) else {
            return vec![];
        };
        Self::bucketize(&s.samples, start_ms, end_ms, period_ms)
    }

    /// Like [`buckets`](Self::buckets), merging every series `keep` accepts.
    pub fn buckets_of(
        &self,
        sb: &SandboxId,
        keep: &dyn Fn(&MetricId) -> bool,
        start_ms: i64,
        end_ms: i64,
        period_ms: i64,
    ) -> Vec<Bucket> {
        let samples: Vec<Sample> = self
            .series
            .list(sb, "")
            .into_iter()
            .filter(|(_, s)| keep(&s.id))
            .flat_map(|(_, s)| s.samples)
            .collect();
        Self::bucketize(&samples, start_ms, end_ms, period_ms)
    }

    fn bucketize(samples: &[Sample], start_ms: i64, end_ms: i64, period_ms: i64) -> Vec<Bucket> {
        let period_ms = period_ms.max(1);
        let mut b: BTreeMap<i64, Bucket> = BTreeMap::new();
        for x in samples
            .iter()
            .filter(|x| x.time_ms >= start_ms && x.time_ms < end_ms)
        {
            let k = start_ms + (x.time_ms - start_ms) / period_ms * period_ms;
            let e = b.entry(k).or_insert(Bucket {
                start_ms: k,
                sum: 0.0,
                count: 0.0,
                min: f64::INFINITY,
                max: f64::NEG_INFINITY,
                values: vec![],
            });
            e.sum += x.sum;
            e.count += x.count;
            e.min = e.min.min(x.min);
            e.max = e.max.max(x.max);
            if e.values.len() < MAX_VALUES {
                e.values
                    .extend(x.values.iter().take(MAX_VALUES - e.values.len()));
            }
        }
        b.into_values().collect()
    }

    /// Evaluates `rule` against the most recent periods of `id`.
    pub fn evaluate(&self, sb: &SandboxId, id: &MetricId, rule: &Rule) -> Evaluation {
        let period = rule.period_s.clamp(1, 604_800) * 1000;
        let end = self.now_ms() + 1;
        let periods = rule.evaluation_periods.clamp(1, alarm::MAX_PERIODS);
        let start = end - period * periods as i64;
        let buckets = self.buckets(sb, id, start, end, period);
        alarm::evaluate(rule, start, period, &buckets)
    }

    // ----- traces

    /// Stores spans; a span with an id already stored replaces it.
    pub fn put_spans(&self, sb: &SandboxId, spans: Vec<Span>) -> Result<(), CloudError> {
        {
            let _g = WRITE.lock();
            let mut by: BTreeMap<String, Vec<Span>> = BTreeMap::new();
            for s in &spans {
                by.entry(s.trace_id.clone()).or_default().push(s.clone());
            }
            for (trace, new) in by {
                let mut all = self.traces.get(sb, &trace).unwrap_or_default();
                for s in new {
                    all.retain(|x| x.span_id != s.span_id);
                    all.push(s);
                }
                all.sort_by_key(|s| s.start_ns);
                self.traces.put(sb, &trace, &all)?;
            }
        }
        otlp::spans(&spans);
        Ok(())
    }

    pub fn trace(&self, sb: &SandboxId, trace_id: &str) -> Vec<Span> {
        self.traces.get(sb, trace_id).unwrap_or_default()
    }

    /// Traces with a span starting in `[start_ns, end_ns)`, oldest first.
    pub fn traces(&self, sb: &SandboxId, start_ns: i64, end_ns: i64) -> Vec<(String, Vec<Span>)> {
        let mut out: Vec<(String, Vec<Span>)> = self
            .traces
            .list(sb, "")
            .into_iter()
            .filter(|(_, spans)| {
                spans
                    .iter()
                    .any(|s| s.start_ns >= start_ns && s.start_ns < end_ns)
            })
            .collect();
        out.sort_by_key(|(_, s)| s.first().map(|x| x.start_ns).unwrap_or_default());
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn engine() -> (Telemetry, Host) {
        let host = mcle_core::build_host(&mcle_core::CoreOptions {
            clock: "fixed:2026-01-01T00:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
        (Telemetry::new(&host), host)
    }

    fn sb() -> SandboxId {
        SandboxId::default()
    }

    fn ev(t: i64, m: &str) -> NewEvent {
        NewEvent {
            time_ms: t,
            message: m.into(),
            fields: Value::Null,
        }
    }

    #[test]
    fn logs_append_read_search_and_retention() {
        let (e, host) = engine();
        let now = e.now_ms();
        assert!(e.create_stream(&sb(), "g", "a", json!({"k": 1})).unwrap());
        assert!(!e.create_stream(&sb(), "g", "a", Value::Null).unwrap());
        assert_eq!(
            e.append(&sb(), "g", "b", vec![ev(now, "x")], false),
            Err(LogError::NoSuchStream)
        );
        e.append(
            &sb(),
            "g",
            "a",
            vec![ev(now - 10, "first"), ev(now - 20, "zeroth")],
            false,
        )
        .unwrap();
        e.append(&sb(), "g", "b", vec![ev(now - 15, "other ERROR")], true)
            .unwrap();
        e.append(&sb(), "h", "c", vec![ev(now, "elsewhere ERROR")], true)
            .unwrap();

        let a = e.read(&sb(), "g", "a", Range::default()).unwrap();
        assert_eq!(
            a.iter().map(|x| x.message.as_str()).collect::<Vec<_>>(),
            ["zeroth", "first"]
        );
        let r = Range {
            start_ms: Some(now - 15),
            end_ms: Some(now),
        };
        assert_eq!(e.read(&sb(), "g", "a", r).unwrap().len(), 1);

        let info = e.streams(&sb(), "g");
        assert_eq!(
            info.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(
            (info[0].count, info[0].first_ms, info[0].bytes),
            (2, Some(now - 20), 11)
        );
        assert_eq!(info[0].meta, json!({"k": 1}));
        assert_eq!(e.groups(&sb()), ["g", "h"]);

        let hits = e.search(&sb(), &|g, _| g == "g", Range::default(), &|x| {
            x.message.contains("ERROR")
        });
        assert_eq!(hits.len(), 1);
        assert_eq!((hits[0].0.as_str(), hits[0].1.as_str()), ("g", "b"));

        e.set_retention(&sb(), "g", Some(86_400_000)).unwrap();
        host.clock.advance(time::Duration::days(2));
        assert!(e
            .read(&sb(), "g", "a", Range::default())
            .unwrap()
            .is_empty());
        assert_eq!(e.read(&sb(), "h", "c", Range::default()).unwrap().len(), 1);

        assert!(e.delete_stream(&sb(), "h", "c"));
        e.delete_group(&sb(), "g");
        assert!(e.streams(&sb(), "g").is_empty());
    }

    #[test]
    fn metrics_and_statistics() {
        let (e, _) = engine();
        let now = e.now_ms();
        let id = MetricId {
            namespace: "App".into(),
            name: "Latency".into(),
            dims: [("Service".to_string(), "api".to_string())].into(),
        };
        let other = MetricId {
            name: "Errors".into(),
            ..id.clone()
        };
        let samples = (1..=10)
            .map(|i| Sample::value(now - 1000 * i, i as f64))
            .collect();
        e.put_metric(&sb(), &id, Some("Milliseconds"), samples)
            .unwrap();
        e.put_metric(
            &sb(),
            &id,
            None,
            vec![Sample::set(now - 70_000, 100.0, 4.0, 10.0, 40.0)],
        )
        .unwrap();
        e.put_metric(&sb(), &other, None, vec![Sample::value(now, 1.0)])
            .unwrap();

        let b = e.buckets(&sb(), &id, now - 60_000, now + 1, 60_000);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].stat("Sum"), Some(55.0));
        assert_eq!(b[0].stat("Average"), Some(5.5));
        assert_eq!(
            (b[0].stat("Minimum"), b[0].stat("Maximum")),
            (Some(1.0), Some(10.0))
        );
        assert_eq!(b[0].stat("SampleCount"), Some(10.0));
        assert_eq!(b[0].stat("p90"), Some(9.0));
        assert_eq!(b[0].stat("p50"), Some(5.0));
        assert_eq!(b[0].stat("p101"), None);

        let all = e.buckets(&sb(), &id, now - 120_000, now + 1, 60_000);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].stat("SampleCount"), Some(4.0));
        assert_eq!(all[0].stat("p50"), None);

        let listed = e.metrics(&sb(), &|m| m.namespace == "App");
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].unit.as_deref(), Some("Milliseconds"));
        let merged = e.buckets_of(
            &sb(),
            &|m| m.namespace == "App",
            now - 60_000,
            now + 1,
            120_000,
        );
        assert_eq!(merged[0].stat("SampleCount"), Some(11.0));
    }

    #[test]
    fn traces_upsert_spans() {
        let (e, _) = engine();
        let span = |id: &str, parent: Option<&str>, start: i64| Span {
            trace_id: "a".repeat(32),
            span_id: id.into(),
            parent_id: parent.map(str::to_string),
            name: "op".into(),
            start_ns: start,
            end_ns: start + 10,
            ..Default::default()
        };
        e.put_spans(&sb(), vec![span("2", Some("1"), 20), span("1", None, 10)])
            .unwrap();
        let mut done = span("2", Some("1"), 20);
        done.error = true;
        e.put_spans(&sb(), vec![done]).unwrap();
        let t = e.trace(&sb(), &"a".repeat(32));
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].span_id, "1");
        assert!(t[1].error);
        assert_eq!(e.traces(&sb(), 0, 15).len(), 1);
        assert!(e.traces(&sb(), 30, 40).is_empty());
    }
}
