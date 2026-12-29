//! Segment documents: how they are read, stored and summed up.

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// A segment or subsegment of one trace, flattened.
#[derive(Clone, Debug)]
pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    /// The name of the service that recorded it: the enclosing segment's.
    pub service: String,
    pub subsegment: bool,
    pub start: f64,
    pub end: f64,
    pub doc: Value,
}

impl Node {
    pub fn flag(&self, name: &str) -> bool {
        self.doc[name] == true
    }

    pub fn ok(&self) -> bool {
        !(self.flag("error") || self.flag("fault") || self.flag("throttle"))
    }

    pub fn http(&self, side: &str, member: &str) -> Option<&Value> {
        self.doc["http"][side].get(member)
    }

    pub fn name(&self) -> &str {
        self.doc["name"].as_str().unwrap_or_default()
    }

    /// A subsegment that stands for a call to something else.
    pub fn is_call(&self) -> bool {
        self.subsegment && matches!(self.doc["namespace"].as_str(), Some("aws" | "remote"))
    }
}

fn walk(doc: &Value, parent: Option<&str>, service: &str, sub: bool, out: &mut Vec<Node>) {
    let id = doc["id"].as_str().unwrap_or_default().to_string();
    let start = doc["start_time"].as_f64().unwrap_or_default();
    let parent = parent
        .map(str::to_string)
        .or_else(|| doc["parent_id"].as_str().map(str::to_string));
    out.push(Node {
        id: id.clone(),
        parent,
        service: service.to_string(),
        subsegment: sub,
        start,
        end: doc["end_time"].as_f64().unwrap_or(start),
        doc: doc.clone(),
    });
    for child in doc["subsegments"].as_array().into_iter().flatten() {
        walk(child, Some(&id), service, true, out);
    }
}

pub struct TraceView {
    pub id: String,
    /// Top-level documents as `BatchGetTraces` returns them: independently sent subsegments
    /// sit inside their parent.
    pub docs: Vec<Value>,
    pub nodes: Vec<Node>,
}

fn attach(doc: &mut Value, parent: &str, child: &Value) -> bool {
    if doc["id"] == parent {
        if !doc["subsegments"].is_array() {
            doc["subsegments"] = json!([]);
        }
        if let Some(list) = doc["subsegments"].as_array_mut() {
            list.retain(|c| c["id"] != child["id"]);
            list.push(child.clone());
        }
        return true;
    }
    doc["subsegments"]
        .as_array_mut()
        .is_some_and(|l| l.iter_mut().any(|c| attach(c, parent, child)))
}

impl TraceView {
    pub fn new(id: String, stored: Vec<Value>) -> Self {
        let (subs, mut docs): (Vec<Value>, Vec<Value>) =
            stored.into_iter().partition(|d| d["type"] == "subsegment");
        let mut orphans = Vec::new();
        for sub in subs {
            let parent = sub["parent_id"].as_str().unwrap_or_default().to_string();
            if !docs.iter_mut().any(|d| attach(d, &parent, &sub)) {
                orphans.push(sub);
            }
        }
        docs.extend(orphans);
        let mut nodes = Vec::new();
        for d in &docs {
            let name = d["name"].as_str().unwrap_or_default().to_string();
            walk(d, None, &name, d["type"] == "subsegment", &mut nodes);
        }
        TraceView { id, docs, nodes }
    }

    pub fn segments(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(|n| !n.subsegment)
    }

    /// The segment requests enter through: one whose parent is not in the trace.
    pub fn entry(&self) -> Option<&Node> {
        let ids: Vec<&str> = self.nodes.iter().map(|n| n.id.as_str()).collect();
        self.segments()
            .filter(|n| n.parent.as_deref().is_none_or(|p| !ids.contains(&p)))
            .min_by(|a, b| a.start.total_cmp(&b.start))
            .or_else(|| self.nodes.first())
    }

    pub fn start(&self) -> f64 {
        self.nodes.iter().map(|n| n.start).fold(f64::MAX, f64::min)
    }

    pub fn end(&self) -> f64 {
        self.nodes.iter().map(|n| n.end).fold(f64::MIN, f64::max)
    }

    pub fn duration(&self) -> f64 {
        round(self.end() - self.start())
    }

    pub fn response_time(&self) -> Option<f64> {
        let e = self.entry()?;
        (!e.flag("in_progress")).then(|| round(e.end - e.start))
    }

    /// Calls between services, by name.
    pub fn calls(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for n in &self.nodes {
            if n.subsegment {
                if n.is_call() {
                    let to = self
                        .segments()
                        .find(|s| s.parent.as_deref() == Some(n.id.as_str()))
                        .map_or_else(|| n.name().to_string(), |s| s.service.clone());
                    out.push((n.service.clone(), to));
                }
            } else if let Some(p) = n
                .parent
                .as_deref()
                .and_then(|p| self.nodes.iter().find(|x| x.id == p))
            {
                if !p.is_call() {
                    out.push((p.service.clone(), n.service.clone()));
                }
            }
        }
        out
    }

    pub fn summary(&self) -> Value {
        let entry = self.entry();
        let service_id = |n: &Node| {
            let mut s = json!({"Name": n.service, "Names": [n.service]});
            if let Some(o) = origin(self, &n.service) {
                s["Type"] = json!(o);
            }
            s
        };
        let mut services: BTreeMap<String, Value> = BTreeMap::new();
        let mut annotations: Map<String, Value> = Map::new();
        let mut users: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let (mut arns, mut instances, mut zones) = (Vec::new(), Vec::new(), Vec::new());
        for n in &self.nodes {
            if !n.subsegment {
                services.insert(n.service.clone(), service_id(n));
            }
            for (k, v) in n.doc["annotations"].as_object().into_iter().flatten() {
                let value = match v {
                    Value::Bool(b) => json!({ "BooleanValue": b }),
                    Value::Number(x) => json!({ "NumberValue": x }),
                    Value::String(s) => json!({ "StringValue": s }),
                    _ => continue,
                };
                let entry = json!({"AnnotationValue": value, "ServiceIds": [service_id(n)]});
                if let Some(list) = annotations
                    .entry(k.clone())
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                {
                    if !list.contains(&entry) {
                        list.push(entry);
                    }
                }
            }
            if let Some(u) = n.doc["user"].as_str() {
                users.entry(u.into()).or_default().push(service_id(n));
            }
            let push = |list: &mut Vec<Value>, key: &str, v: &Value| {
                if let Some(s) = v.as_str() {
                    let item = json!({ key: s });
                    if !list.contains(&item) {
                        list.push(item);
                    }
                }
            };
            push(&mut arns, "ARN", &n.doc["resource_arn"]);
            push(&mut instances, "Id", &n.doc["aws"]["ec2"]["instance_id"]);
            push(
                &mut zones,
                "Name",
                &n.doc["aws"]["ec2"]["availability_zone"],
            );
        }
        let mut http = Map::new();
        if let Some(e) = entry {
            for (out, side, member) in [
                ("HttpURL", "request", "url"),
                ("HttpMethod", "request", "method"),
                ("UserAgent", "request", "user_agent"),
                ("ClientIp", "request", "client_ip"),
                ("HttpStatus", "response", "status"),
            ] {
                if let Some(v) = e.http(side, member) {
                    http.insert(out.into(), v.clone());
                }
            }
        }
        let any = |f: &str| self.nodes.iter().any(|n| n.flag(f));
        let mut out = json!({
            "Id": self.id,
            "StartTime": self.start(),
            "Duration": self.duration(),
            "HasFault": any("fault"),
            "HasError": any("error"),
            "HasThrottle": any("throttle"),
            "IsPartial": any("in_progress"),
            "Http": http,
            "Annotations": annotations,
            "Users": users.into_iter().map(|(u, s)| json!({"UserName": u, "ServiceIds": s})).collect::<Vec<_>>(),
            "ServiceIds": services.into_values().collect::<Vec<_>>(),
            "ResourceARNs": arns,
            "InstanceIds": instances,
            "AvailabilityZones": zones,
        });
        if let Some(t) = self.response_time() {
            out["ResponseTime"] = json!(t);
        }
        if let Some(e) = entry {
            out["EntryPoint"] = service_id(e);
        }
        out
    }
}

/// Seconds, to the microsecond.
pub fn round(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

fn origin(trace: &TraceView, service: &str) -> Option<String> {
    trace
        .segments()
        .filter(|n| n.service == service)
        .find_map(|n| n.doc["origin"].as_str().map(str::to_string))
}

#[derive(Default)]
struct Stats {
    ok: u64,
    throttle: u64,
    error: u64,
    fault: u64,
    total: u64,
    time: f64,
    /// Response times in milliseconds.
    histogram: BTreeMap<i64, u64>,
}

impl Stats {
    fn add(&mut self, n: &Node) {
        self.total += 1;
        self.time += n.end - n.start;
        if n.flag("fault") {
            self.fault += 1;
        } else if n.flag("throttle") {
            self.throttle += 1;
        } else if n.flag("error") {
            self.error += 1;
        } else {
            self.ok += 1;
        }
        *self
            .histogram
            .entry(((n.end - n.start) * 1000.0).round() as i64)
            .or_default() += 1;
    }

    fn json(&self) -> Value {
        json!({
            "OkCount": self.ok,
            "ErrorStatistics": {"ThrottleCount": self.throttle, "OtherCount": self.error,
                                "TotalCount": self.throttle + self.error},
            "FaultStatistics": {"OtherCount": self.fault, "TotalCount": self.fault},
            "TotalCount": self.total,
            "TotalResponseTime": round(self.time),
        })
    }

    fn histogram(&self) -> Value {
        json!(self
            .histogram
            .iter()
            .map(|(ms, c)| json!({"Value": *ms as f64 / 1000.0, "Count": c}))
            .collect::<Vec<_>>())
    }
}

struct Svc {
    kind: Option<String>,
    start: f64,
    end: f64,
    root: bool,
    stats: Stats,
    edges: BTreeMap<String, (f64, f64, Stats)>,
}

impl Svc {
    fn new(kind: Option<String>) -> Self {
        Svc {
            kind,
            start: f64::MAX,
            end: f64::MIN,
            root: false,
            stats: Stats::default(),
            edges: BTreeMap::new(),
        }
    }

    fn seen(&mut self, n: &Node) {
        self.start = self.start.min(n.start);
        self.end = self.end.max(n.end);
    }

    fn edge(&mut self, to: &str, n: &Node) {
        let e = self
            .edges
            .entry(to.to_string())
            .or_insert_with(|| (f64::MAX, f64::MIN, Stats::default()));
        e.0 = e.0.min(n.start);
        e.1 = e.1.max(n.end);
        e.2.add(n);
    }
}

/// The key of the node standing for whoever sent the first request.
const CLIENT: &str = "\u{1}client";

/// The services of `traces` and the calls between them.
pub fn graph(traces: &[TraceView]) -> Vec<Value> {
    let mut by: BTreeMap<String, Svc> = BTreeMap::new();
    for t in traces {
        let entry = t.entry().map(|e| e.id.clone());
        for n in t.segments() {
            let svc = by
                .entry(n.service.clone())
                .or_insert_with(|| Svc::new(origin(t, &n.service)));
            svc.seen(n);
            svc.stats.add(n);
            if Some(&n.id) == entry.as_ref() {
                svc.root = true;
                let client = by
                    .entry(CLIENT.into())
                    .or_insert_with(|| Svc::new(Some("client".into())));
                client.seen(n);
                client.edge(&n.service, n);
            }
        }
        for n in &t.nodes {
            if n.subsegment && n.is_call() {
                let served = t
                    .segments()
                    .find(|s| s.parent.as_deref() == Some(n.id.as_str()));
                let to = match served {
                    Some(s) => s.service.clone(),
                    None => {
                        let kind = match n.doc["namespace"].as_str() {
                            Some("aws") => "AWS",
                            _ => "remote",
                        };
                        let target = by
                            .entry(n.name().to_string())
                            .or_insert_with(|| Svc::new(Some(kind.into())));
                        target.seen(n);
                        target.stats.add(n);
                        n.name().to_string()
                    }
                };
                if let Some(from) = by.get_mut(&n.service) {
                    from.edge(&to, n);
                }
            } else if !n.subsegment {
                let parent = n
                    .parent
                    .as_deref()
                    .and_then(|p| t.nodes.iter().find(|x| x.id == p))
                    .filter(|p| !p.is_call() && p.service != n.service);
                if let Some(p) = parent {
                    if let Some(from) = by.get_mut(&p.service) {
                        from.edge(&n.service, n);
                    }
                }
            }
        }
    }
    let ids: BTreeMap<&str, usize> = by
        .keys()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    by.iter()
        .map(|(key, s)| {
            let name = if key == CLIENT {
                by.iter()
                    .find(|(_, s)| s.root)
                    .map(|(k, _)| k.clone())
                    .unwrap_or_default()
            } else {
                key.clone()
            };
            let edges: Vec<Value> = s
                .edges
                .iter()
                .filter_map(|(to, (start, end, stats))| {
                    Some(json!({
                        "ReferenceId": ids.get(to.as_str())?, "StartTime": start, "EndTime": end,
                        "SummaryStatistics": stats.json(),
                        "ResponseTimeHistogram": stats.histogram(), "Aliases": [],
                    }))
                })
                .collect();
            let mut v = json!({
                "ReferenceId": ids[key.as_str()], "Name": name, "Names": [name],
                "State": if key == CLIENT { "unknown" } else { "active" },
                "StartTime": s.start, "EndTime": s.end, "Edges": edges,
            });
            if let Some(k) = &s.kind {
                v["Type"] = json!(k);
            }
            if s.root {
                v["Root"] = json!(true);
            }
            if key != CLIENT {
                v["SummaryStatistics"] = s.stats.json();
                v["DurationHistogram"] = s.stats.histogram();
                v["ResponseTimeHistogram"] = s.stats.histogram();
            }
            v
        })
        .collect()
}
