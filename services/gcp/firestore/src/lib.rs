#![forbid(unsafe_code)]

mod admin;
#[path = "../gen/mod.rs"]
pub mod gen;
mod stream;
mod value;

use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Range, Record, Write, WriteError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, MessageSink, MessageSource, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest, StreamOp,
};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// Firestore documents. Each database is a kvdoc container; a document's partition key is
/// its collection path (`users/u1/orders`) and its sort key its id.
pub struct Firestore {
    kv: KvdocEngine,
    crud: CrudEngine,
    host: Host,
    last: Mutex<OffsetDateTime>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Firestore {
        kv: KvdocEngine::new(host),
        crud: CrudEngine::new(host),
        host: host.clone(),
        last: Mutex::new(OffsetDateTime::UNIX_EPOCH),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::NotFound, "NOT_FOUND", msg)
}

fn precondition(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "FAILED_PRECONDITION", msg)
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

/// `projects/p/databases/d/documents`, the root every name is under.
struct Db {
    container: String,
    root: String,
}

impl Db {
    fn new(input: &OpInput) -> Db {
        let p = input.param("projectsId").unwrap_or_default();
        let d = input.param("databasesId").unwrap_or("(default)");
        Db {
            container: format!("gcp-firestore/{p}/{d}"),
            root: format!("projects/{p}/databases/{d}/documents"),
        }
    }

    /// From `projects/p/databases/d`.
    fn of(database: &str) -> Result<Db, CloudError> {
        match database.split('/').collect::<Vec<_>>()[..] {
            ["projects", p, "databases", d] if !p.is_empty() && !d.is_empty() => Ok(Db {
                container: format!("gcp-firestore/{p}/{d}"),
                root: format!("{database}/documents"),
            }),
            _ => Err(invalid(format!("Invalid database name \"{database}\"."))),
        }
    }

    /// The path below the root (`users/u1`), from a full name or a relative one.
    fn rel<'a>(&self, name: &'a str) -> Result<&'a str, CloudError> {
        if let Some(r) = name.strip_prefix(&self.root) {
            return Ok(r.trim_start_matches('/'));
        }
        if name.starts_with("projects/") {
            return Err(invalid(format!(
                "Document name \"{name}\" lacks the database root {}.",
                self.root
            )));
        }
        Ok(name.trim_start_matches('/'))
    }

    fn name(&self, rel: &str) -> String {
        format!("{}/{rel}", self.root)
    }

    /// `(collection path, id)` of a document path.
    fn split(&self, rel: &str) -> Result<(String, String), CloudError> {
        let segs: Vec<&str> = rel.split('/').collect();
        if !segs.len().is_multiple_of(2) || segs.iter().any(|s| s.is_empty()) {
            return Err(invalid(format!(
                "Document name \"{}\" has odd number of segments.",
                self.name(rel)
            )));
        }
        let (id, coll) = segs
            .split_last()
            .ok_or_else(|| invalid("empty document name"))?;
        Ok((coll.join("/"), (*id).to_string()))
    }
}

fn render(db: &Db, r: &Record, mask: Option<&[Vec<String>]>) -> Value {
    let (Key::S(coll), Some(Key::S(id))) = (&r.pk, &r.sk) else {
        return Value::Null;
    };
    let fields = r.doc["fields"].as_object().cloned().unwrap_or_default();
    let fields = match mask {
        Some(m) => value::project(&fields, m),
        None => fields,
    };
    let mut d = json!({
        "name": db.name(&format!("{coll}/{id}")),
        "createTime": r.doc["createTime"],
        "updateTime": r.doc["updateTime"],
    });
    if !fields.is_empty() {
        d["fields"] = Value::Object(fields);
    }
    d
}

/// A `DocumentMask`. Protobuf JSON omits an empty `fieldPaths`, and an empty mask is still a
/// mask: it keeps the stored fields.
fn mask_of(v: &Value) -> Option<Vec<Vec<String>>> {
    v.is_object().then(|| {
        v["fieldPaths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(value::field_path)
            .collect()
    })
}

fn query_all<'a>(input: &'a OpInput, key: &str) -> Vec<&'a str> {
    input
        .query
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

fn mask_from_query(input: &OpInput, key: &str) -> Option<Vec<Vec<String>>> {
    let v = query_all(input, key);
    (!v.is_empty()).then(|| v.into_iter().map(value::field_path).collect())
}

/// The documented limit on maps inside one another; a field path builds one per segment.
const MAX_FIELD_DEPTH: usize = 20;

fn check_depth(p: &Plan) -> Result<(), CloudError> {
    let transforms = p.transforms.iter().filter_map(|t| t["fieldPath"].as_str());
    let longest = p
        .mask
        .iter()
        .flatten()
        .map(Vec::len)
        .chain(transforms.map(|t| value::field_path(t).len()))
        .max();
    if longest.is_some_and(|n| n > MAX_FIELD_DEPTH) {
        return Err(invalid(format!(
            "A field path is deeper than the maximum of {MAX_FIELD_DEPTH} nested maps."
        )));
    }
    Ok(())
}

/// What one write does to its document.
struct Plan {
    rel: String,
    /// `None` deletes.
    fields: Option<Map<String, Value>>,
    mask: Option<Vec<Vec<String>>>,
    transforms: Vec<Value>,
    exists: Option<bool>,
    update_time: Option<String>,
    /// A `transform` write needs the document to exist.
    transform_only: bool,
}

fn plan_of(db: &Db, w: &Value) -> Result<Plan, CloudError> {
    let (exists, update_time) = (
        w["currentDocument"]["exists"].as_bool(),
        w["currentDocument"]["updateTime"]
            .as_str()
            .map(str::to_string),
    );
    if let Some(name) = w["delete"].as_str() {
        return Ok(Plan {
            rel: db.rel(name)?.to_string(),
            fields: None,
            mask: None,
            transforms: Vec::new(),
            exists,
            update_time,
            transform_only: false,
        });
    }
    if let Some(t) = w.get("transform") {
        return Ok(Plan {
            rel: db
                .rel(t["document"].as_str().unwrap_or_default())?
                .to_string(),
            fields: Some(Map::new()),
            mask: Some(Vec::new()),
            transforms: t["fieldTransforms"].as_array().cloned().unwrap_or_default(),
            exists: exists.or(Some(true)),
            update_time,
            transform_only: true,
        });
    }
    let doc = w
        .get("update")
        .ok_or_else(|| invalid("A write must have an update, delete or transform."))?;
    Ok(Plan {
        rel: db
            .rel(doc["name"].as_str().unwrap_or_default())?
            .to_string(),
        fields: Some(doc["fields"].as_object().cloned().unwrap_or_default()),
        mask: w.get("updateMask").and_then(mask_of),
        transforms: w["updateTransforms"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        exists,
        update_time,
        transform_only: false,
    })
}

impl Firestore {
    /// A commit time later than every earlier one, so update times always change.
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

    /// Applies `plans` atomically (or each on its own when `atomic` is false). Returns
    /// each write's result or error.
    fn apply(
        &self,
        sb: &SandboxId,
        db: &Db,
        plans: Vec<Plan>,
        atomic: bool,
    ) -> Result<(String, Vec<Result<Value, CloudError>>), CloudError> {
        for p in &plans {
            check_depth(p)?;
        }
        let at = timestamp(self.commit_time());
        if !atomic {
            let mut out = Vec::new();
            for p in plans {
                out.push(
                    self.apply(sb, db, vec![p], true)
                        .and_then(|(_, mut r)| r.remove(0)),
                );
            }
            return Ok((at, out));
        }
        let results: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let mut writes = Vec::new();
        for p in plans {
            let (coll, id) = db.split(&p.rel)?;
            let name = db.name(&p.rel);
            let at = at.clone();
            let results = results.clone();
            writes.push(Write {
                container: db.container.clone(),
                pk: Key::S(coll),
                sk: Some(Key::S(id)),
                decide: Box::new(move |old: Option<&Record>| -> Result<Change, CloudError> {
                    match (p.exists, old) {
                        (Some(true), None) => {
                            return Err(not_found(format!("No document to update: {name}")))
                        }
                        (Some(false), Some(_)) => {
                            return Err(err(
                                ErrorKind::AlreadyExists,
                                "ALREADY_EXISTS",
                                format!("Document already exists: {name}"),
                            ))
                        }
                        _ => {}
                    }
                    if let Some(t) = &p.update_time {
                        // As instants: protobuf JSON drops trailing zero digits.
                        let held = old.and_then(|r| r.doc["updateTime"].as_str());
                        if held.is_none_or(|h| value::timestamp_key(h) != value::timestamp_key(t)) {
                            return Err(precondition(format!(
                                "The update time of {name} does not match the precondition."
                            )));
                        }
                    }
                    let Some(new_fields) = p.fields else {
                        results
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(json!({"updateTime": at}));
                        return Ok(if old.is_some() {
                            Change::Delete
                        } else {
                            Change::Keep
                        });
                    };
                    let mut fields = match (&p.mask, old) {
                        (Some(_), Some(r)) => {
                            r.doc["fields"].as_object().cloned().unwrap_or_default()
                        }
                        _ => Map::new(),
                    };
                    match &p.mask {
                        Some(m) => {
                            for path in m {
                                match value::get(&new_fields, path) {
                                    Some(v) => value::set(&mut fields, path, v.clone()),
                                    None => value::remove(&mut fields, path),
                                }
                            }
                        }
                        None => fields = new_fields,
                    }
                    let mut transform_results = Vec::new();
                    for t in &p.transforms {
                        let path = value::field_path(t["fieldPath"].as_str().unwrap_or_default());
                        let v = value::transform(value::get(&fields, &path), t, &at)
                            .map_err(invalid)?;
                        transform_results.push(v.clone());
                        value::set(&mut fields, &path, v);
                    }
                    let created = old
                        .and_then(|r| r.doc["createTime"].as_str())
                        .unwrap_or(&at)
                        .to_string();
                    let mut res = json!({"updateTime": at});
                    if !transform_results.is_empty() || p.transform_only {
                        res["transformResults"] = json!(transform_results);
                    }
                    results.lock().unwrap_or_else(|e| e.into_inner()).push(res);
                    Ok(Change::Put {
                        doc: json!({"fields": fields, "createTime": created, "updateTime": at}),
                        index: BTreeMap::new(),
                        expires: None,
                    })
                }),
            });
        }
        match self.kv.write_sequential(sb, writes) {
            Ok(_) => {
                let r = results.lock().unwrap_or_else(|e| e.into_inner()).clone();
                Ok((at, r.into_iter().map(Ok).collect()))
            }
            Err(WriteError::Refused(_, e)) => Err(e),
            Err(WriteError::Store(e)) => Err(e),
            Err(WriteError::Duplicate(_)) => Err(invalid("duplicate write")),
        }
    }

    fn get(&self, sb: &SandboxId, db: &Db, rel: &str) -> Result<Option<Record>, CloudError> {
        let (coll, id) = db.split(rel)?;
        Ok(self
            .kv
            .get(sb, &db.container, &Key::S(coll), Some(&Key::S(id))))
    }

    /// Cursors that split a collection group query into about `partitionCount` parts, taken
    /// from the documents it matches now.
    fn partitions(
        &self,
        sb: &SandboxId,
        db: &Db,
        parent: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let wanted = b["partitionCount"]
            .as_u64()
            .or_else(|| b["partitionCount"].as_str()?.parse().ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| invalid("partitionCount must be positive."))?;
        if b["structuredQuery"]["from"][0]["allDescendants"] != json!(true) {
            return Err(invalid(
                "Only collection group queries can be partitioned (allDescendants).",
            ));
        }
        let rows = self.parent_op(
            sb,
            db,
            "runQuery",
            parent,
            &json!({"structuredQuery": b["structuredQuery"]}),
        )?;
        let mut names: Vec<&str> = rows
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["document"]["name"].as_str())
            .collect();
        names.sort_unstable();
        // `partitionCount` is the most cursors to return.
        let parts = (wanted as usize).saturating_add(1).min(names.len());
        let cursors: Vec<Value> = (1..parts)
            .map(|i| {
                let name = names[i * names.len() / parts];
                json!({"values": [{"referenceValue": name}], "before": true})
            })
            .collect();
        Ok(json!({"partitions": cursors}))
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        if op.starts_with("projects.databases.") && !op.contains(".documents.") {
            return self.admin(ctx, op, input);
        }
        let db = Db::new(input);
        let b = &input.body;
        let name = input.param("name").unwrap_or_default();
        let read_time = || timestamp(self.host.clock.now());
        // `{name+}` routes also catch `parent:runQuery` and friends, and list vs get.
        for verb in [
            "runQuery",
            "runAggregationQuery",
            "partitionQuery",
            "listCollectionIds",
        ] {
            if let Some(parent) = name.strip_suffix(&format!(":{verb}")) {
                let parent = format!("documents/{parent}");
                if verb == "partitionQuery" {
                    return self.partitions(sb, &db, &parent, b);
                }
                return self.parent_op(sb, &db, verb, &parent, b);
            }
        }
        let op = op.rsplit('.').next().unwrap_or(op);
        let op = match op {
            "runQuery" | "runAggregationQuery" | "listCollectionIds" => {
                return self.parent_op(sb, &db, op, name, b)
            }
            "partitionQuery" => return self.partitions(sb, &db, name, b),
            "get" | "list" | "listDocuments" => {
                if name.split('/').count().is_multiple_of(2) {
                    "get"
                } else {
                    "list"
                }
            }
            o => o,
        };
        match op {
            "get" => {
                let r = self.get(sb, &db, name)?.ok_or_else(|| {
                    not_found(format!("Document \"{}\" not found.", db.name(name)))
                })?;
                Ok(render(
                    &db,
                    &r,
                    mask_from_query(input, "mask.fieldPaths").as_deref(),
                ))
            }
            "list" => {
                let size = input
                    .query("pageSize")
                    .and_then(|v| v.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .unwrap_or(usize::MAX);
                let start = input
                    .query("pageToken")
                    .and_then(|t| B64.decode(t).ok())
                    .and_then(|v| String::from_utf8(v).ok());
                let mask = mask_from_query(input, "mask.fieldPaths");
                let mut docs: Vec<Record> = self
                    .kv
                    .partition(
                        sb,
                        &db.container,
                        None,
                        &Key::S(name.to_string()),
                        &Range::All,
                    )
                    .into_iter()
                    .filter(|r| match (&start, &r.sk) {
                        (Some(s), Some(Key::S(id))) => id.as_str() >= s.as_str(),
                        _ => true,
                    })
                    .collect();
                if let Some(o) = input.query("orderBy") {
                    let paths: Vec<(Vec<String>, bool)> = o
                        .split(',')
                        .map(|p| {
                            let mut it = p.split_whitespace();
                            let f = value::field_path(it.next().unwrap_or_default());
                            (f, it.next().is_some_and(|d| d.eq_ignore_ascii_case("desc")))
                        })
                        .collect();
                    docs.sort_by(|a, b| {
                        for (p, desc) in &paths {
                            let fa = a.doc["fields"].as_object().and_then(|f| value::get(f, p));
                            let fb = b.doc["fields"].as_object().and_then(|f| value::get(f, p));
                            let o = match (fa, fb) {
                                (Some(x), Some(y)) => value::cmp(x, y),
                                (None, Some(_)) => Ordering::Less,
                                (Some(_), None) => Ordering::Greater,
                                _ => Ordering::Equal,
                            };
                            if o != Ordering::Equal {
                                return if *desc { o.reverse() } else { o };
                            }
                        }
                        Ordering::Equal
                    });
                }
                let more = docs.len() > size;
                let next = more.then(|| match &docs[size].sk {
                    Some(Key::S(id)) => B64.encode(id),
                    _ => String::new(),
                });
                docs.truncate(size);
                let mut out = json!({
                    "documents": docs.iter().map(|r| render(&db, r, mask.as_deref())).collect::<Vec<_>>()
                });
                if let Some(n) = next {
                    out["nextPageToken"] = json!(n);
                }
                Ok(out)
            }
            "createDocument" => {
                let segs = name.split('/').count();
                if segs.is_multiple_of(2) {
                    return Err(invalid(format!(
                        "\"{}\" is not a collection.",
                        db.name(name)
                    )));
                }
                let id = match input.query("documentId").filter(|s| !s.is_empty()) {
                    Some(id) => id.to_string(),
                    None => auto_id(&format!(
                        "{name}{}",
                        self.commit_time().unix_timestamp_nanos()
                    )),
                };
                let rel = format!("{name}/{id}");
                let plan = Plan {
                    rel: rel.clone(),
                    fields: Some(b["fields"].as_object().cloned().unwrap_or_default()),
                    mask: None,
                    transforms: Vec::new(),
                    exists: Some(false),
                    update_time: None,
                    transform_only: false,
                };
                self.apply(sb, &db, vec![plan], true)?;
                let r = self
                    .get(sb, &db, &rel)?
                    .ok_or_else(|| not_found("lost write"))?;
                Ok(render(
                    &db,
                    &r,
                    mask_from_query(input, "mask.fieldPaths").as_deref(),
                ))
            }
            "patch" => {
                let plan = Plan {
                    rel: name.to_string(),
                    fields: Some(b["fields"].as_object().cloned().unwrap_or_default()),
                    mask: mask_from_query(input, "updateMask.fieldPaths"),
                    transforms: Vec::new(),
                    exists: input.query("currentDocument.exists").map(|v| v == "true"),
                    update_time: input
                        .query("currentDocument.updateTime")
                        .map(str::to_string),
                    transform_only: false,
                };
                self.apply(sb, &db, vec![plan], true)?;
                let r = self
                    .get(sb, &db, name)?
                    .ok_or_else(|| not_found("lost write"))?;
                Ok(render(
                    &db,
                    &r,
                    mask_from_query(input, "mask.fieldPaths").as_deref(),
                ))
            }
            "delete" => {
                let plan = Plan {
                    rel: name.to_string(),
                    fields: None,
                    mask: None,
                    transforms: Vec::new(),
                    exists: input.query("currentDocument.exists").map(|v| v == "true"),
                    update_time: input
                        .query("currentDocument.updateTime")
                        .map(str::to_string),
                    transform_only: false,
                };
                self.apply(sb, &db, vec![plan], true)?;
                Ok(json!({}))
            }
            "batchGet" => {
                let mask = b.get("mask").and_then(mask_of);
                let rt = read_time();
                let mut out = Vec::new();
                for (i, n) in b["documents"].as_array().into_iter().flatten().enumerate() {
                    let n = n.as_str().unwrap_or_default();
                    let rel = db.rel(n)?;
                    let mut item = match self.get(sb, &db, rel)? {
                        Some(r) => {
                            json!({"found": render(&db, &r, mask.as_deref()), "readTime": rt})
                        }
                        None => json!({"missing": n, "readTime": rt}),
                    };
                    if i == 0 && b.get("newTransaction").is_some() {
                        item["transaction"] = json!(self.new_transaction());
                    }
                    out.push(item);
                }
                Ok(Value::Array(out))
            }
            "beginTransaction" => Ok(json!({"transaction": self.new_transaction()})),
            "rollback" => Ok(json!({})),
            "commit" | "batchWrite" => {
                let plans = b["writes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|w| plan_of(&db, w))
                    .collect::<Result<Vec<_>, _>>()?;
                let atomic = op == "commit";
                let (at, results) = self.apply(sb, &db, plans, atomic)?;
                if atomic {
                    let wr: Vec<Value> = results.into_iter().filter_map(Result::ok).collect();
                    Ok(json!({"writeResults": wr, "commitTime": at}))
                } else {
                    let mut wr = Vec::new();
                    let mut status = Vec::new();
                    for r in results {
                        match r {
                            Ok(v) => {
                                wr.push(v);
                                status.push(json!({}));
                            }
                            Err(e) => {
                                wr.push(json!({}));
                                status.push(
                                    json!({"code": grpc_code(&e.code), "message": e.message}),
                                );
                            }
                        }
                    }
                    Ok(json!({"writeResults": wr, "status": status}))
                }
            }
            o => Err(CloudError::not_implemented("firestore", o)),
        }
    }

    fn new_transaction(&self) -> String {
        B64.encode(format!("tx-{}", self.commit_time().unix_timestamp_nanos()))
    }

    fn parent_op(
        &self,
        sb: &SandboxId,
        db: &Db,
        verb: &str,
        parent: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let parent = parent
            .strip_prefix("documents")
            .unwrap_or(parent)
            .trim_start_matches('/');
        let rt = timestamp(self.host.clock.now());
        match verb {
            "listCollectionIds" => {
                let prefix = if parent.is_empty() {
                    String::new()
                } else {
                    format!("{parent}/")
                };
                let mut ids: Vec<String> = self
                    .kv
                    .all(sb, &db.container)
                    .into_iter()
                    .filter_map(|r| match r.pk {
                        Key::S(c) => c
                            .strip_prefix(&prefix)
                            .map(|rest| rest.split('/').next().unwrap_or_default().to_string()),
                        _ => None,
                    })
                    .collect();
                ids.sort();
                ids.dedup();
                if let Some(t) = b["pageToken"].as_str() {
                    ids.retain(|i| i.as_str() > t);
                }
                let size = b["pageSize"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .unwrap_or(u64::MAX) as usize;
                let mut out = json!({});
                if ids.len() > size {
                    ids.truncate(size);
                    out["nextPageToken"] = json!(ids[size - 1]);
                }
                out["collectionIds"] = json!(ids);
                Ok(out)
            }
            "runQuery" => {
                let q = &b["structuredQuery"];
                let docs = self.run(sb, db, parent, q)?;
                let mask = q["select"]["fields"].as_array().map(|f| {
                    f.iter()
                        .filter_map(|x| x["fieldPath"].as_str())
                        .filter(|p| *p != "__name__")
                        .map(value::field_path)
                        .collect::<Vec<_>>()
                });
                let mut out: Vec<Value> = docs
                    .iter()
                    .map(|r| json!({"document": render(db, r, mask.as_deref()), "readTime": rt}))
                    .collect();
                if out.is_empty() {
                    out.push(json!({"readTime": rt}));
                }
                if b.get("newTransaction").is_some() {
                    out[0]["transaction"] = json!(self.new_transaction());
                }
                Ok(Value::Array(out))
            }
            _ => {
                let sq = &b["structuredAggregationQuery"];
                let docs = self.run(sb, db, parent, &sq["structuredQuery"])?;
                let mut fields = Map::new();
                for a in sq["aggregations"].as_array().into_iter().flatten() {
                    let alias = a["alias"].as_str().unwrap_or("field_1").to_string();
                    let v = if let Some(c) = a.get("count") {
                        let up_to = c["upTo"]
                            .as_str()
                            .and_then(|s| s.parse::<usize>().ok())
                            .or(c["upTo"].as_u64().map(|n| n as usize))
                            .unwrap_or(usize::MAX);
                        json!({"integerValue": docs.len().min(up_to).to_string()})
                    } else {
                        let key = if a.get("sum").is_some() { "sum" } else { "avg" };
                        let path = value::field_path(
                            a[key]["field"]["fieldPath"].as_str().unwrap_or_default(),
                        );
                        let vals: Vec<&Value> = docs
                            .iter()
                            .filter_map(|r| {
                                r.doc["fields"]
                                    .as_object()
                                    .and_then(|f| value::get(f, &path))
                            })
                            .filter(|v| value::number(v).is_some())
                            .collect();
                        let total: f64 = vals.iter().filter_map(|v| value::number(v)).sum();
                        let all_int = vals.iter().all(|v| value::integer(v).is_some());
                        match key {
                            "sum" if all_int => {
                                json!({"integerValue": vals.iter().filter_map(|v| value::integer(v)).sum::<i64>().to_string()})
                            }
                            "sum" => json!({"doubleValue": total}),
                            _ if vals.is_empty() => json!({"nullValue": null}),
                            _ => json!({"doubleValue": total / vals.len() as f64}),
                        }
                    };
                    fields.insert(alias, v);
                }
                Ok(json!([{"result": {"aggregateFields": fields}, "readTime": rt}]))
            }
        }
    }

    /// Runs a structured query under `parent` (a document path, or empty for the root).
    fn run(
        &self,
        sb: &SandboxId,
        db: &Db,
        parent: &str,
        q: &Value,
    ) -> Result<Vec<Record>, CloudError> {
        let from = q["from"]
            .as_array()
            .and_then(|f| f.first())
            .cloned()
            .unwrap_or_default();
        let coll = from["collectionId"].as_str().unwrap_or_default();
        let descendants = from["allDescendants"].as_bool().unwrap_or(false);
        let prefix = if parent.is_empty() {
            String::new()
        } else {
            format!("{parent}/")
        };
        let mut docs: Vec<Record> = if descendants {
            self.kv
                .all(sb, &db.container)
                .into_iter()
                .filter(|r| match &r.pk {
                    Key::S(c) => {
                        c.starts_with(&prefix)
                            && (coll.is_empty() || c == coll || c.ends_with(&format!("/{coll}")))
                    }
                    _ => false,
                })
                .collect()
        } else {
            self.kv.partition(
                sb,
                &db.container,
                None,
                &Key::S(format!("{prefix}{coll}")),
                &Range::All,
            )
        };
        let name_of = |r: &Record| -> Value {
            match (&r.pk, &r.sk) {
                (Key::S(c), Some(Key::S(id))) => {
                    json!({"referenceValue": db.name(&format!("{c}/{id}"))})
                }
                _ => Value::Null,
            }
        };
        let field = |r: &Record, path: &str| -> Option<Value> {
            if path == "__name__" {
                return Some(name_of(r));
            }
            r.doc["fields"]
                .as_object()
                .and_then(|f| value::get(f, &value::field_path(path)))
                .cloned()
        };
        if let Some(w) = q.get("where") {
            let mut kept = Vec::new();
            for r in docs {
                if eval(w, &|p| field(&r, p))? {
                    kept.push(r);
                }
            }
            docs = kept;
        }
        let mut order: Vec<(String, bool)> = q["orderBy"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                (
                    o["field"]["fieldPath"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    enum_name(&o["direction"], DIRECTIONS) == "DESCENDING",
                )
            })
            .collect();
        if order.is_empty() {
            for f in inequality_fields(q.get("where")) {
                order.push((f, false));
            }
        }
        if !order.iter().any(|(f, _)| f == "__name__") {
            let desc = order.last().is_some_and(|(_, d)| *d);
            order.push(("__name__".into(), desc));
        }
        docs.retain(|r| order.iter().all(|(f, _)| field(r, f).is_some()));
        let keyed_cmp = |a: &[Value], b: &[Value]| -> Ordering {
            for (i, (_, desc)) in order.iter().enumerate() {
                let (Some(x), Some(y)) = (a.get(i), b.get(i)) else {
                    break;
                };
                let o = value::cmp(x, y);
                if o != Ordering::Equal {
                    return if *desc { o.reverse() } else { o };
                }
            }
            Ordering::Equal
        };
        let mut keyed: Vec<(Vec<Value>, Record)> = docs
            .into_iter()
            .map(|r| {
                let k = order
                    .iter()
                    .map(|(f, _)| field(&r, f).unwrap_or(Value::Null))
                    .collect();
                (k, r)
            })
            .collect();
        keyed.sort_by(|(a, _), (b, _)| keyed_cmp(a, b));
        let cursor = |c: &Value| -> Vec<Value> {
            c["values"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(
                    |(i, v)| match (order.get(i), v["referenceValue"].as_str()) {
                        (Some((f, _)), Some(r))
                            if f == "__name__" && !r.starts_with("projects/") =>
                        {
                            json!({"referenceValue": db.name(&format!("{prefix}{coll}/{r}"))})
                        }
                        _ => v,
                    },
                )
                .collect()
        };
        if let Some(s) = q.get("startAt") {
            let c = cursor(s);
            let before = s["before"].as_bool().unwrap_or(false);
            keyed.retain(|(k, _)| {
                let o = keyed_cmp(k, &c);
                o == Ordering::Greater || (before && o == Ordering::Equal)
            });
        }
        if let Some(e) = q.get("endAt") {
            let c = cursor(e);
            let before = e["before"].as_bool().unwrap_or(false);
            keyed.retain(|(k, _)| {
                let o = keyed_cmp(k, &c);
                o == Ordering::Less || (!before && o == Ordering::Equal)
            });
        }
        let offset = q["offset"].as_u64().unwrap_or(0) as usize;
        let limit = q["limit"]
            .as_u64()
            .or(q["limit"]["value"].as_u64())
            .map_or(usize::MAX, |n| n as usize);
        Ok(keyed
            .into_iter()
            .map(|(_, r)| r)
            .skip(offset)
            .take(limit)
            .collect())
    }
}

/// An enum as its name, whether sent by name or (with `enum-encoding=int`) by number.
fn enum_name<'a>(v: &'a Value, names: &[&'a str]) -> &'a str {
    match v {
        Value::String(s) => s,
        n => n
            .as_u64()
            .and_then(|i| names.get(i as usize).copied())
            .unwrap_or_default(),
    }
}

const FIELD_OPS: &[&str] = &[
    "",
    "LESS_THAN",
    "LESS_THAN_OR_EQUAL",
    "GREATER_THAN",
    "GREATER_THAN_OR_EQUAL",
    "EQUAL",
    "NOT_EQUAL",
    "ARRAY_CONTAINS",
    "IN",
    "ARRAY_CONTAINS_ANY",
    "NOT_IN",
];
const UNARY_OPS: &[&str] = &["", "", "IS_NAN", "IS_NULL", "IS_NOT_NAN", "IS_NOT_NULL"];
const COMPOSITE_OPS: &[&str] = &["", "AND", "OR"];
const DIRECTIONS: &[&str] = &["", "ASCENDING", "DESCENDING"];

fn inequality_fields(w: Option<&Value>) -> Vec<String> {
    let Some(w) = w else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(f) = w.get("fieldFilter") {
        if matches!(
            enum_name(&f["op"], FIELD_OPS),
            "LESS_THAN"
                | "LESS_THAN_OR_EQUAL"
                | "GREATER_THAN"
                | "GREATER_THAN_OR_EQUAL"
                | "NOT_EQUAL"
                | "NOT_IN"
        ) {
            out.push(
                f["field"]["fieldPath"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
        }
    }
    for c in w["compositeFilter"]["filters"]
        .as_array()
        .into_iter()
        .flatten()
    {
        for f in inequality_fields(Some(c)) {
            if !out.contains(&f) {
                out.push(f);
            }
        }
    }
    out
}

fn eval(w: &Value, field: &dyn Fn(&str) -> Option<Value>) -> Result<bool, CloudError> {
    if let Some(c) = w.get("compositeFilter") {
        let filters = c["filters"].as_array().cloned().unwrap_or_default();
        let or = enum_name(&c["op"], COMPOSITE_OPS) == "OR";
        for f in &filters {
            let hit = eval(f, field)?;
            if or && hit {
                return Ok(true);
            }
            if !or && !hit {
                return Ok(false);
            }
        }
        return Ok(!or || filters.is_empty());
    }
    if let Some(u) = w.get("unaryFilter") {
        let v = field(u["field"]["fieldPath"].as_str().unwrap_or_default());
        return Ok(match enum_name(&u["op"], UNARY_OPS) {
            "IS_NULL" => v.as_ref().is_some_and(value::is_null),
            "IS_NOT_NULL" => v.as_ref().is_some_and(|v| !value::is_null(v)),
            "IS_NAN" => v.as_ref().is_some_and(value::is_nan),
            "IS_NOT_NAN" => v
                .as_ref()
                .is_some_and(|v| value::number(v).is_some() && !value::is_nan(v)),
            o => return Err(invalid(format!("Unknown unary operator {o}."))),
        });
    }
    let f = w
        .get("fieldFilter")
        .ok_or_else(|| invalid("A filter must be a field, unary or composite filter."))?;
    let Some(v) = field(f["field"]["fieldPath"].as_str().unwrap_or_default()) else {
        return Ok(false);
    };
    let x = &f["value"];
    let o = value::cmp(&v, x);
    let comparable = value::same_class(&v, x) && !value::is_nan(&v) && !value::is_nan(x);
    Ok(match enum_name(&f["op"], FIELD_OPS) {
        "EQUAL" => value::equal(&v, x),
        "NOT_EQUAL" => !value::is_null(&v) && !value::equal(&v, x),
        "LESS_THAN" => comparable && o == Ordering::Less,
        "LESS_THAN_OR_EQUAL" => comparable && o != Ordering::Greater,
        "GREATER_THAN" => comparable && o == Ordering::Greater,
        "GREATER_THAN_OR_EQUAL" => comparable && o != Ordering::Less,
        "ARRAY_CONTAINS" => value::array_contains(&v, x),
        "IN" => value::values_of(x).iter().any(|e| value::equal(&v, e)),
        "NOT_IN" => !value::is_null(&v) && !value::values_of(x).iter().any(|e| value::equal(&v, e)),
        "ARRAY_CONTAINS_ANY" => value::values_of(x)
            .iter()
            .any(|e| value::array_contains(&v, e)),
        o => return Err(invalid(format!("Unknown operator {o}."))),
    })
}

fn grpc_code(code: &str) -> i32 {
    match code {
        "NOT_FOUND" => 5,
        "ALREADY_EXISTS" => 6,
        "FAILED_PRECONDITION" => 9,
        "INVALID_ARGUMENT" => 3,
        _ => 13,
    }
}

/// A 20-character document id, as clients generate them.
fn auto_id(seed: &str) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    (0..20)
        .map(|i| {
            h = h.rotate_left(7) ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            CHARS[(h % CHARS.len() as u64) as usize] as char
        })
        .collect()
}

#[async_trait::async_trait]
impl ServiceFacade for Firestore {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn stream_ops(&self) -> &'static [StreamOp] {
        &stream::STREAMS
    }

    async fn dispatch_stream(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        if op == gen::op::PROJECTS_DATABASES_DOCUMENTS_LISTEN {
            self.listen(ctx, input, output).await
        } else {
            self.write_stream(ctx, input, output).await
        }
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
