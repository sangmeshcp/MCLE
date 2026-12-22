#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Range, Record, Write, WriteError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// Datastore entities. Each namespace is a kvdoc container; an entity's partition key is
/// its kind and its sort key its encoded key path, which sorts as Datastore orders keys.
pub struct Datastore {
    kv: KvdocEngine,
    host: Host,
    last: Mutex<OffsetDateTime>,
    next_id: Mutex<i64>,
}

// Where the next allocated ID is kept, so that restored state cannot hand one out twice.
const IDS_NS: &str = "_aux.datastore-ids";

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Datastore {
        kv: KvdocEngine::new(host),
        host: host.clone(),
        last: Mutex::new(OffsetDateTime::UNIX_EPOCH),
        next_id: Mutex::new(5_629_499_534_213_120),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

fn timestamp(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.microsecond()
    )
}

fn micros(t: OffsetDateTime) -> i64 {
    (t.unix_timestamp_nanos() / 1000) as i64
}

fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => s.parse().ok(),
        n => n.as_i64(),
    }
}

/// Where a key lives: `(project, database, namespace)`.
struct Partition {
    project: String,
    database: String,
    namespace: String,
}

impl Partition {
    fn container(&self) -> String {
        format!(
            "gcp-datastore/{}/{}/{}",
            self.project, self.database, self.namespace
        )
    }

    fn json(&self) -> Value {
        let mut p = json!({"projectId": self.project});
        if !self.database.is_empty() {
            p["databaseId"] = json!(self.database);
        }
        if !self.namespace.is_empty() {
            p["namespaceId"] = json!(self.namespace);
        }
        p
    }
}

struct Req<'a> {
    project: &'a str,
    database: &'a str,
}

impl Req<'_> {
    fn partition(&self, p: &Value) -> Partition {
        Partition {
            project: p["projectId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(self.project)
                .to_string(),
            database: p["databaseId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(self.database)
                .to_string(),
            namespace: p["namespaceId"].as_str().unwrap_or_default().to_string(),
        }
    }
}

/// `(kind, id, name)`.
type Elem = (String, Option<i64>, Option<String>);

/// One element of a key path; `id` and `name` both unset means incomplete.
fn element(e: &Value) -> Result<Elem, CloudError> {
    let kind = e["kind"]
        .as_str()
        .filter(|k| !k.is_empty())
        .ok_or_else(|| invalid("A key path element must have a kind."))?;
    let id = e.get("id").and_then(int_of).filter(|i| *i != 0);
    let name = e["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(str::to_string);
    Ok((kind.to_string(), id, name))
}

fn path_of(key: &Value) -> Result<Vec<Elem>, CloudError> {
    let path = key["path"]
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("A key must have a path."))?;
    path.iter().map(element).collect()
}

/// Sortable encoding of a complete key path (ids before names, ids numerically).
fn encode(path: &[Elem]) -> String {
    let mut s = String::new();
    for (kind, id, name) in path {
        s.push_str(kind);
        s.push('\u{1}');
        match (id, name) {
            (Some(i), _) => s.push_str(&format!("0{i:020}")),
            (_, Some(n)) => {
                s.push('1');
                s.push_str(n);
            }
            _ => {}
        }
        s.push('\u{2}');
    }
    s
}

fn is_complete(path: &[Elem]) -> bool {
    path.iter().all(|(_, i, n)| i.is_some() || n.is_some())
}

fn key_json(part: &Partition, path: &[Elem]) -> Value {
    json!({
        "partitionId": part.json(),
        "path": path.iter().map(|(k, i, n)| {
            let mut e = json!({"kind": k});
            if let Some(i) = i { e["id"] = json!(i.to_string()); }
            if let Some(n) = n { e["name"] = json!(n); }
            e
        }).collect::<Vec<_>>(),
    })
}

fn kind_of(v: &Value) -> &str {
    v.as_object()
        .and_then(|o| o.keys().find(|k| k.ends_with("Value")).map(String::as_str))
        .unwrap_or("nullValue")
}

fn rank(v: &Value) -> u8 {
    match kind_of(v) {
        "nullValue" => 0,
        "integerValue" | "timestampValue" => 1,
        "booleanValue" => 2,
        "blobValue" => 3,
        "stringValue" => 4,
        "doubleValue" => 5,
        "geoPointValue" => 6,
        "keyValue" => 7,
        _ => 8,
    }
}

fn num_key(v: &Value) -> i128 {
    match kind_of(v) {
        "integerValue" => int_of(&v["integerValue"]).unwrap_or(0) as i128,
        _ => time::OffsetDateTime::parse(
            v["timestampValue"].as_str().unwrap_or_default(),
            &time::format_description::well_known::Rfc3339,
        )
        .map(|t| t.unix_timestamp_nanos() / 1000)
        .unwrap_or(0),
    }
}

fn double(v: &Value) -> f64 {
    match &v["doubleValue"] {
        Value::String(s) => match s.as_str() {
            "Infinity" => f64::INFINITY,
            "-Infinity" => f64::NEG_INFINITY,
            _ => f64::NAN,
        },
        n => n.as_f64().unwrap_or(f64::NAN),
    }
}

fn cmp(a: &Value, b: &Value) -> Ordering {
    let (ra, rb) = (rank(a), rank(b));
    if ra != rb {
        return ra.cmp(&rb);
    }
    match ra {
        1 => num_key(a).cmp(&num_key(b)),
        2 => a["booleanValue"]
            .as_bool()
            .cmp(&b["booleanValue"].as_bool()),
        3 => {
            let d = |v: &Value| {
                base64::engine::general_purpose::STANDARD
                    .decode(v["blobValue"].as_str().unwrap_or_default())
                    .unwrap_or_default()
            };
            d(a).cmp(&d(b))
        }
        4 => a["stringValue"].as_str().cmp(&b["stringValue"].as_str()),
        5 => {
            let (x, y) = (double(a), double(b));
            match (x.is_nan(), y.is_nan()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
            }
        }
        6 => {
            let g = |v: &Value, k: &str| v["geoPointValue"][k].as_f64().unwrap_or(0.0);
            g(a, "latitude")
                .total_cmp(&g(b, "latitude"))
                .then(g(a, "longitude").total_cmp(&g(b, "longitude")))
        }
        7 => {
            let e = |v: &Value| {
                path_of(&v["keyValue"])
                    .map(|p| encode(&p))
                    .unwrap_or_default()
            };
            e(a).cmp(&e(b))
        }
        _ => Ordering::Equal,
    }
}

/// The indexed values of a property: array elements one by one, nothing when unindexed.
fn indexed(v: &Value) -> Vec<Value> {
    if v["excludeFromIndexes"].as_bool() == Some(true) {
        return Vec::new();
    }
    match v["arrayValue"]["values"].as_array() {
        Some(a) if kind_of(v) == "arrayValue" => a
            .iter()
            .filter(|e| e["excludeFromIndexes"].as_bool() != Some(true))
            .cloned()
            .collect(),
        _ if kind_of(v) == "arrayValue" => Vec::new(),
        _ => vec![v.clone()],
    }
}

/// Only the value itself, for comparison.
fn bare(v: &Value) -> Value {
    let k = kind_of(v);
    json!({ k: v[k] })
}

/// A stored entity and its values under `__key__` and each property.
struct Row {
    rec: Record,
    key: Value,
}

impl Row {
    fn values(&self, prop: &str) -> Vec<Value> {
        if prop == "__key__" {
            return vec![json!({"keyValue": self.key})];
        }
        let mut v = &self.rec.doc["properties"];
        for seg in prop.split('.') {
            v = if v.get(seg).is_some() {
                &v[seg]
            } else {
                &v["entityValue"]["properties"][seg]
            };
        }
        if v.is_null() {
            return Vec::new();
        }
        indexed(v).iter().map(bare).collect()
    }
}

impl Datastore {
    fn commit_time(&self) -> OffsetDateTime {
        let now = self.host.clock.now();
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        let t = if now > *last {
            now
        } else {
            *last + time::Duration::microseconds(1)
        };
        *last = t;
        t
    }

    /// Raises the next free ID to at least `floor`, then takes `count` of them; returns the first.
    fn take_ids(&self, sb: &SandboxId, floor: i64, count: i64) -> i64 {
        let mut next = self.next_id.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self.host.state.get(IDS_NS, sb, "next");
        let first = (*next)
            .max(floor)
            .max(saved.and_then(|v| v.as_i64()).unwrap_or(0));
        *next = first + count;
        self.host.state.put(IDS_NS, sb, "next", json!(*next));
        first
    }

    fn allocate(&self, sb: &SandboxId, path: &mut [Elem]) {
        if let Some(last) = path.last_mut() {
            if last.1.is_none() && last.2.is_none() {
                last.1 = Some(self.take_ids(sb, 0, 1));
            }
        }
    }

    fn render(&self, part: &Partition, r: &Record, mask: Option<&[String]>) -> Value {
        let path = path_of(&r.doc["key"]).unwrap_or_default();
        let mut props = r.doc["properties"].as_object().cloned().unwrap_or_default();
        if let Some(m) = mask {
            props.retain(|k, _| m.iter().any(|p| p == k || p.starts_with(&format!("{k}."))));
        }
        let mut e = json!({"key": key_json(part, &path)});
        if !props.is_empty() {
            e["properties"] = Value::Object(props);
        }
        json!({
            "entity": e,
            "version": r.doc["version"],
            "createTime": r.doc["createTime"],
            "updateTime": r.doc["updateTime"],
        })
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let b = &input.body;
        let project = input.param("projectId").unwrap_or_default();
        let req = Req {
            project,
            database: b["databaseId"].as_str().unwrap_or_default(),
        };
        let now = self.host.clock.now();
        let read_time = timestamp(now);
        let new_tx = b["readOptions"].get("newTransaction").is_some()
            || b["transactionOptions"].is_object()
            || op == "projects.beginTransaction";
        let mut out = match op {
            "projects.lookup" => {
                let mask: Option<Vec<String>> = b["propertyMask"]["paths"].as_array().map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                });
                let mut found = Vec::new();
                let mut missing = Vec::new();
                for k in b["keys"].as_array().into_iter().flatten() {
                    let part = req.partition(&k["partitionId"]);
                    let path = path_of(k)?;
                    if !is_complete(&path) {
                        return Err(invalid("Lookup keys must be complete."));
                    }
                    let kind = path.last().map(|p| p.0.clone()).unwrap_or_default();
                    match self.kv.get(
                        sb,
                        &part.container(),
                        &Key::S(kind),
                        Some(&Key::S(encode(&path))),
                    ) {
                        Some(r) => found.push(self.render(&part, &r, mask.as_deref())),
                        None => missing.push(json!({
                            "entity": {"key": key_json(&part, &path)},
                            "version": micros(now).to_string(),
                        })),
                    }
                }
                let mut o = json!({"readTime": read_time});
                if !found.is_empty() {
                    o["found"] = json!(found);
                }
                if !missing.is_empty() {
                    o["missing"] = json!(missing);
                }
                o
            }
            "projects.allocateIds" => {
                let mut keys = Vec::new();
                for k in b["keys"].as_array().into_iter().flatten() {
                    let part = req.partition(&k["partitionId"]);
                    let mut path = path_of(k)?;
                    let last = path.last().cloned().unwrap_or_default();
                    if last.1.is_some() || last.2.is_some() {
                        return Err(invalid("allocateIds keys must be incomplete."));
                    }
                    self.allocate(sb, &mut path);
                    keys.push(key_json(&part, &path));
                }
                json!({"keys": keys})
            }
            "projects.reserveIds" => {
                for k in b["keys"].as_array().into_iter().flatten() {
                    if let Some(id) = path_of(k)?.last().and_then(|e| e.1) {
                        self.take_ids(sb, id + 1, 0);
                    }
                }
                json!({})
            }
            "projects.beginTransaction" | "projects.rollback" => json!({}),
            "projects.commit" => self.commit(sb, &req, b)?,
            "projects.runQuery" => {
                let q = match (b.get("query"), b.get("gqlQuery")) {
                    (Some(q), _) => q,
                    (None, Some(_)) => {
                        return Err(err(
                            ErrorKind::NotImplemented,
                            "UNIMPLEMENTED",
                            "GQL queries are not supported; use structured queries.",
                        ))
                    }
                    _ => return Err(invalid("A query is required.")),
                };
                let part = req.partition(&b["partitionId"]);
                let (batch, _) = self.query(sb, &part, q, &read_time)?;
                json!({"batch": batch, "query": q})
            }
            "projects.runAggregationQuery" => {
                let aq = &b["aggregationQuery"];
                let part = req.partition(&b["partitionId"]);
                let mut nested = aq["nestedQuery"].clone();
                if let Some(o) = nested.as_object_mut() {
                    o.remove("limit");
                    o.remove("offset");
                }
                let (_, rows) = self.query(sb, &part, &nested, &read_time)?;
                let rows = apply_window(rows, &aq["nestedQuery"]);
                let mut props = Map::new();
                for a in aq["aggregations"].as_array().into_iter().flatten() {
                    let alias = a["alias"].as_str().unwrap_or("property_1").to_string();
                    let v = if let Some(c) = a.get("count") {
                        let up_to = c["upTo"]
                            .as_i64()
                            .or(int_of(&c["upTo"]))
                            .unwrap_or(i64::MAX);
                        json!({"integerValue": (rows.len() as i64).min(up_to).to_string()})
                    } else {
                        let k = if a.get("sum").is_some() { "sum" } else { "avg" };
                        let prop = a[k]["property"]["name"].as_str().unwrap_or_default();
                        let vals: Vec<Value> = rows
                            .iter()
                            .flat_map(|r| r.values(prop))
                            .filter(|v| matches!(kind_of(v), "integerValue" | "doubleValue"))
                            .collect();
                        let total: f64 = vals
                            .iter()
                            .map(|v| {
                                int_of(&v["integerValue"]).map_or_else(|| double(v), |i| i as f64)
                            })
                            .sum();
                        let all_int = vals.iter().all(|v| kind_of(v) == "integerValue");
                        match k {
                            "sum" if all_int => {
                                json!({"integerValue": vals.iter().filter_map(|v| int_of(&v["integerValue"])).sum::<i64>().to_string()})
                            }
                            "sum" => json!({"doubleValue": total}),
                            _ if vals.is_empty() => json!({"nullValue": null}),
                            _ => json!({"doubleValue": total / vals.len() as f64}),
                        }
                    };
                    props.insert(alias, v);
                }
                json!({
                    "batch": {
                        "aggregationResults": [{"aggregateProperties": props}],
                        "moreResults": "NO_MORE_RESULTS",
                        "readTime": read_time,
                    },
                    "query": aq,
                })
            }
            o => return Err(CloudError::not_implemented("datastore", o)),
        };
        if new_tx {
            out["transaction"] = json!(B64.encode(format!("tx-{}", micros(self.commit_time()))));
        }
        Ok(out)
    }

    fn commit(&self, sb: &SandboxId, req: &Req, b: &Value) -> Result<Value, CloudError> {
        let at_t = self.commit_time();
        let at = timestamp(at_t);
        let version = micros(at_t).to_string();
        let results: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let mut writes = Vec::new();
        for m in b["mutations"].as_array().into_iter().flatten() {
            if m.get("propertyTransforms").is_some() {
                return Err(err(
                    ErrorKind::NotImplemented,
                    "UNIMPLEMENTED",
                    "Property transforms are not supported.",
                ));
            }
            let (mode, key) = ["insert", "update", "upsert"]
                .into_iter()
                .find_map(|k| m.get(k).map(|e| (k, &e["key"])))
                .or_else(|| m.get("delete").map(|k| ("delete", k)))
                .ok_or_else(|| invalid("A mutation must insert, update, upsert or delete."))?;
            let part = req.partition(&key["partitionId"]);
            let mut path = path_of(key)?;
            let allocated = mode != "update" && mode != "delete" && !is_complete(&path);
            if allocated {
                self.allocate(sb, &mut path);
            }
            if !is_complete(&path) {
                return Err(invalid(format!("A {mode} mutation needs a complete key.")));
            }
            let kj = key_json(&part, &path);
            let props = m[mode]["properties"].clone();
            let base_version = m.get("baseVersion").and_then(int_of);
            let base_time = m["updateTime"].as_str().map(str::to_string);
            let (at, version, results) = (at.clone(), version.clone(), results.clone());
            writes.push(Write {
                container: part.container(),
                pk: Key::S(path.last().map(|p| p.0.clone()).unwrap_or_default()),
                sk: Some(Key::S(encode(&path))),
                decide: Box::new(move |old: Option<&Record>| -> Result<Change, CloudError> {
                    let mut res = json!({"version": version, "updateTime": at});
                    if allocated {
                        res["key"] = kj.clone();
                    }
                    let current = old.and_then(|r| int_of(&r.doc["version"])).unwrap_or(0);
                    let conflict = base_version.is_some_and(|v| v != current)
                        || base_time.as_ref().is_some_and(|t| {
                            old.and_then(|r| r.doc["updateTime"].as_str()) != Some(t.as_str())
                        });
                    let push = |r: Value| results.lock().unwrap_or_else(|e| e.into_inner()).push(r);
                    if conflict {
                        let mut r = json!({"conflictDetected": true});
                        if let Some(o) = old {
                            r["version"] = o.doc["version"].clone();
                        }
                        push(r);
                        return Ok(Change::Keep);
                    }
                    match (mode, old) {
                        ("insert", Some(_)) => {
                            return Err(err(
                                ErrorKind::AlreadyExists,
                                "ALREADY_EXISTS",
                                "entity already exists",
                            ))
                        }
                        ("update", None) => {
                            return Err(err(
                                ErrorKind::NotFound,
                                "NOT_FOUND",
                                "no entity to update",
                            ))
                        }
                        ("delete", _) => {
                            push(res);
                            return Ok(if old.is_some() {
                                Change::Delete
                            } else {
                                Change::Keep
                            });
                        }
                        _ => {}
                    }
                    let created = old
                        .and_then(|r| r.doc["createTime"].as_str())
                        .unwrap_or(&at)
                        .to_string();
                    res["createTime"] = json!(created);
                    push(res);
                    Ok(Change::Put {
                        doc: json!({
                            "key": kj,
                            "properties": if props.is_object() { props } else { json!({}) },
                            "version": version,
                            "createTime": created,
                            "updateTime": at,
                        }),
                        index: BTreeMap::new(),
                        expires: None,
                    })
                }),
            });
        }
        match self.kv.write_sequential(sb, writes) {
            Ok(_) => {}
            Err(WriteError::Refused(_, e)) | Err(WriteError::Store(e)) => return Err(e),
            Err(WriteError::Duplicate(_)) => return Err(invalid("duplicate mutation")),
        }
        let r = results.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let n = r.len();
        Ok(json!({"mutationResults": r, "indexUpdates": n, "commitTime": at}))
    }

    fn query(
        &self,
        sb: &SandboxId,
        part: &Partition,
        q: &Value,
        read_time: &str,
    ) -> Result<(Value, Vec<Row>), CloudError> {
        let kinds: Vec<&str> = q["kind"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|k| k["name"].as_str())
            .collect();
        if kinds.len() > 1 {
            return Err(invalid("A query can have at most one kind."));
        }
        let container = part.container();
        let recs = match kinds.first() {
            Some(k) => self
                .kv
                .partition(sb, &container, None, &Key::S(k.to_string()), &Range::All),
            None => self.kv.all(sb, &container),
        };
        let mut rows: Vec<Row> = Vec::new();
        for rec in recs {
            let path = path_of(&rec.doc["key"]).unwrap_or_default();
            let key = key_json(part, &path);
            let row = Row { rec, key };
            if let Some(f) = q.get("filter") {
                if !eval(f, &row)? {
                    continue;
                }
            }
            rows.push(row);
        }
        let mut order: Vec<(String, bool)> = q["order"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                (
                    o["property"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    enum_name(&o["direction"], DIRECTIONS) == "DESCENDING",
                )
            })
            .collect();
        if !order.iter().any(|(p, _)| p == "__key__") {
            order.push(("__key__".into(), false));
        }
        let projection: Vec<String> = q["projection"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["property"]["name"].as_str().map(str::to_string))
            .collect();
        rows.retain(|r| {
            order.iter().all(|(p, _)| !r.values(p).is_empty())
                && projection.iter().all(|p| !r.values(p).is_empty())
        });
        let sort_key = |r: &Row| -> Vec<Value> {
            order
                .iter()
                .map(|(p, desc)| {
                    let mut v = r.values(p);
                    v.sort_by(cmp);
                    let pick = if *desc { v.pop() } else { v.into_iter().next() };
                    pick.unwrap_or(Value::Null)
                })
                .collect()
        };
        let keyed_cmp = |a: &[Value], b: &[Value]| -> Ordering {
            for (i, (_, desc)) in order.iter().enumerate() {
                let o = cmp(&a[i], &b[i]);
                if o != Ordering::Equal {
                    return if *desc { o.reverse() } else { o };
                }
            }
            Ordering::Equal
        };
        let mut keyed: Vec<(Vec<Value>, Row)> =
            rows.into_iter().map(|r| (sort_key(&r), r)).collect();
        keyed.sort_by(|a, b| keyed_cmp(&a.0, &b.0));
        let decode = |c: &Value| -> Option<Vec<Value>> {
            let s = c.as_str().filter(|s| !s.is_empty())?;
            let raw = B64.decode(s).ok()?;
            serde_json::from_slice::<Vec<Value>>(&raw)
                .ok()
                .filter(|v| v.len() == order.len())
        };
        if let Some(c) = decode(&q["startCursor"]) {
            keyed.retain(|(k, _)| keyed_cmp(k, &c) == Ordering::Greater);
        }
        if let Some(c) = decode(&q["endCursor"]) {
            keyed.retain(|(k, _)| keyed_cmp(k, &c) != Ordering::Greater);
        }
        let distinct: Vec<String> = q["distinctOn"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p["name"].as_str().map(str::to_string))
            .collect();
        if !distinct.is_empty() {
            let mut seen: Vec<Vec<Value>> = Vec::new();
            keyed.retain(|(_, r)| {
                let k: Vec<Value> = distinct
                    .iter()
                    .flat_map(|p| r.values(p).into_iter().take(1))
                    .collect();
                let dup = seen.iter().any(|s| {
                    s.len() == k.len()
                        && s.iter().zip(&k).all(|(a, b)| cmp(a, b) == Ordering::Equal)
                });
                if !dup {
                    seen.push(k);
                }
                !dup
            });
        }
        let cursor_of = |k: &[Value]| B64.encode(serde_json::to_vec(k).unwrap_or_default());
        let offset = q["offset"].as_u64().unwrap_or(0) as usize;
        let limit = q["limit"]
            .as_u64()
            .or(q["limit"]["value"].as_u64())
            .map(|n| n as usize);
        let skipped = offset.min(keyed.len());
        let skipped_cursor = (skipped > 0).then(|| cursor_of(&keyed[skipped - 1].0));
        let mut rest: Vec<(Vec<Value>, Row)> = keyed.into_iter().skip(offset).collect();
        let more = limit.is_some_and(|l| rest.len() > l);
        if let Some(l) = limit {
            rest.truncate(l);
        }
        let keys_only = projection.len() == 1 && projection[0] == "__key__";
        let result_type = if keys_only {
            "KEY_ONLY"
        } else if projection.is_empty() {
            "FULL"
        } else {
            "PROJECTION"
        };
        let results: Vec<Value> = rest
            .iter()
            .map(|(k, r)| {
                let mut e = if keys_only {
                    json!({"entity": {"key": r.key}, "version": r.rec.doc["version"]})
                } else if projection.is_empty() {
                    self.render(part, &r.rec, None)
                } else {
                    let mut props = Map::new();
                    for p in &projection {
                        if let Some(v) = r.values(p).into_iter().next() {
                            props.insert(p.clone(), v);
                        }
                    }
                    json!({"entity": {"key": r.key, "properties": props}, "version": r.rec.doc["version"]})
                };
                e["cursor"] = json!(cursor_of(k));
                e
            })
            .collect();
        let end = rest
            .last()
            .map(|(k, _)| cursor_of(k))
            .or(skipped_cursor.clone())
            .or_else(|| q["startCursor"].as_str().map(str::to_string))
            .unwrap_or_default();
        let mut batch = json!({
            "entityResultType": result_type,
            "entityResults": results,
            "endCursor": end,
            "moreResults": if more { "MORE_RESULTS_AFTER_LIMIT" } else { "NO_MORE_RESULTS" },
            "readTime": read_time,
        });
        if skipped > 0 {
            batch["skippedResults"] = json!(skipped);
            batch["skippedCursor"] = json!(skipped_cursor);
        }
        Ok((batch, rest.into_iter().map(|(_, r)| r).collect()))
    }
}

fn apply_window(rows: Vec<Row>, q: &Value) -> Vec<Row> {
    let offset = q["offset"].as_u64().unwrap_or(0) as usize;
    let limit = q["limit"]
        .as_u64()
        .or(q["limit"]["value"].as_u64())
        .map_or(usize::MAX, |n| n as usize);
    rows.into_iter().skip(offset).take(limit).collect()
}

/// An enum as its name, whether sent by name or (with `enum-encoding=int`) by number.
fn enum_name<'a>(v: &'a Value, names: &[(u64, &'a str)]) -> &'a str {
    match v {
        Value::String(s) => s,
        n => n
            .as_u64()
            .and_then(|i| names.iter().find(|(k, _)| *k == i).map(|(_, s)| *s))
            .unwrap_or_default(),
    }
}

const PROPERTY_OPS: &[(u64, &str)] = &[
    (1, "LESS_THAN"),
    (2, "LESS_THAN_OR_EQUAL"),
    (3, "GREATER_THAN"),
    (4, "GREATER_THAN_OR_EQUAL"),
    (5, "EQUAL"),
    (6, "IN"),
    (9, "NOT_EQUAL"),
    (11, "HAS_ANCESTOR"),
    (13, "NOT_IN"),
];
const COMPOSITE_OPS: &[(u64, &str)] = &[(1, "AND"), (2, "OR")];
const DIRECTIONS: &[(u64, &str)] = &[(1, "ASCENDING"), (2, "DESCENDING")];

fn eval(f: &Value, row: &Row) -> Result<bool, CloudError> {
    if let Some(c) = f.get("compositeFilter") {
        let filters = c["filters"].as_array().cloned().unwrap_or_default();
        let or = enum_name(&c["op"], COMPOSITE_OPS) == "OR";
        for x in &filters {
            let hit = eval(x, row)?;
            if or && hit {
                return Ok(true);
            }
            if !or && !hit {
                return Ok(false);
            }
        }
        return Ok(!or || filters.is_empty());
    }
    let p = f
        .get("propertyFilter")
        .ok_or_else(|| invalid("A filter must be a property or composite filter."))?;
    let prop = p["property"]["name"].as_str().unwrap_or_default();
    let x = bare(&p["value"]);
    let op = enum_name(&p["op"], PROPERTY_OPS);
    if op == "HAS_ANCESTOR" {
        let anc = path_of(&p["value"]["keyValue"]).map(|a| encode(&a))?;
        return Ok(path_of(&row.key)
            .map(|k| encode(&k))
            .unwrap_or_default()
            .starts_with(&anc));
    }
    let list: Vec<Value> = p["value"]["arrayValue"]["values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(bare)
        .collect();
    let vals = row.values(prop);
    let eq = |a: &Value, b: &Value| rank(a) == rank(b) && cmp(a, b) == Ordering::Equal;
    Ok(match op {
        "EQUAL" => vals.iter().any(|v| eq(v, &x)),
        "NOT_EQUAL" => vals.iter().any(|v| !eq(v, &x)),
        "LESS_THAN" => vals
            .iter()
            .any(|v| rank(v) == rank(&x) && cmp(v, &x) == Ordering::Less),
        "LESS_THAN_OR_EQUAL" => vals
            .iter()
            .any(|v| rank(v) == rank(&x) && cmp(v, &x) != Ordering::Greater),
        "GREATER_THAN" => vals
            .iter()
            .any(|v| rank(v) == rank(&x) && cmp(v, &x) == Ordering::Greater),
        "GREATER_THAN_OR_EQUAL" => vals
            .iter()
            .any(|v| rank(v) == rank(&x) && cmp(v, &x) != Ordering::Less),
        "IN" => vals.iter().any(|v| list.iter().any(|e| eq(v, e))),
        "NOT_IN" => vals.iter().any(|v| !list.iter().any(|e| eq(v, e))),
        o => return Err(invalid(format!("Unknown operator {o}."))),
    })
}

#[async_trait::async_trait]
impl ServiceFacade for Datastore {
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
        Ok(OpOutput::json(self.handle(ctx, meta.name, &input)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_sort_ids_before_names() {
        let p = |e: Value| path_of(&json!({"path": [e]})).unwrap();
        let a = encode(&p(json!({"kind": "K", "id": "9"})));
        let b = encode(&p(json!({"kind": "K", "id": "10"})));
        let c = encode(&p(json!({"kind": "K", "name": "a"})));
        assert!(a < b && b < c);
        assert_eq!(
            cmp(&json!({"integerValue": "5"}), &json!({"doubleValue": 1.0})),
            Ordering::Less
        );
    }
}
