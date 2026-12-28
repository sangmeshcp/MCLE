#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod couch;
mod mango;

use base64::Engine as _;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Record, Write, WriteError};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use sha2::Digest;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

const SEQ_NS: &str = "_aux.cloudant-seq";

/// Cloudant (CouchDB) databases. Each account's database names are records of one kvdoc
/// container; each database's documents are records of their own container keyed by `_id`.
pub struct Cloudant {
    kv: KvdocEngine,
    host: Host,
    seq: Mutex<u64>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cloudant {
        kv: KvdocEngine::new(host),
        host: host.clone(),
        seq: Mutex::new(0),
    })
}

type Reply = Result<OpOutput, OpOutput>;

fn fail(status: u16, error: &str, reason: impl Into<String>) -> OpOutput {
    OpOutput::json_status(status, json!({"error": error, "reason": reason.into()}))
}

fn no_db() -> OpOutput {
    fail(404, "not_found", "Database does not exist.")
}

fn conflict() -> OpOutput {
    fail(409, "conflict", "Document update conflict.")
}

fn store(e: CloudError) -> OpOutput {
    fail(500, "internal_server_error", e.message)
}

fn valid_db_name(n: &str) -> bool {
    let mut c = n.chars();
    c.next().is_some_and(|f| f.is_ascii_lowercase())
        && c.all(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || "_$()+-/".contains(x))
}

fn seq_str(n: u64) -> String {
    format!("{n}-g1AAAAMCLE")
}

fn seq_of(v: &Value) -> u64 {
    match v {
        Value::Number(n) => n.as_u64().unwrap_or(0),
        Value::String(s) => s
            .split('-')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0),
        _ => 0,
    }
}

/// Options from the JSON body, then from query parameters (which carry JSON values).
fn options(input: &OpInput) -> Map<String, Value> {
    let mut o = input.body.as_object().cloned().unwrap_or_default();
    for (k, v) in &input.query {
        let parsed = serde_json::from_str::<Value>(v).unwrap_or_else(|_| Value::String(v.clone()));
        o.entry(
            k.replace("startkey", "start_key")
                .replace("endkey", "end_key"),
        )
        .or_insert(parsed);
    }
    o
}

fn flag(o: &Map<String, Value>, k: &str) -> bool {
    match o.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        _ => false,
    }
}

fn number(o: &Map<String, Value>, k: &str) -> Option<usize> {
    match o.get(k)? {
        Value::Number(n) => n.as_u64().map(|n| n as usize),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn rev_of(prev: Option<&str>, body: &Value) -> String {
    let n = prev
        .and_then(|r| r.split('-').next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0)
        + 1;
    let mut h = sha2::Sha256::new();
    h.update(prev.unwrap_or_default().as_bytes());
    h.update(body.to_string().as_bytes());
    let hex: String = h
        .finalize()
        .iter()
        .take(16)
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{n}-{hex}")
}

/// The document as clients see it: `_id`, `_rev`, then its fields.
fn render(r: &Record) -> Value {
    let Key::S(id) = &r.pk else {
        return Value::Null;
    };
    let mut d = Map::new();
    d.insert("_id".into(), json!(id));
    d.insert("_rev".into(), r.doc["rev"].clone());
    if r.doc["deleted"] == true {
        d.insert("_deleted".into(), json!(true));
    }
    for (k, v) in r.doc["body"].as_object().into_iter().flatten() {
        let v = if k == "_attachments" {
            couch::stubs(v)
        } else {
            v.clone()
        };
        d.insert(k.clone(), v);
    }
    Value::Object(d)
}

fn live(r: &Record) -> bool {
    r.doc["deleted"] != true
}

/// The fields of an index or sort: `["a", {"b": "desc"}]` as `(field, descending)`.
fn sort_fields(v: &Value) -> Vec<(String, bool)> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| match f {
            Value::String(s) => Some((s.clone(), false)),
            Value::Object(o) => o.iter().next().map(|(k, d)| (k.clone(), d == "desc")),
            _ => None,
        })
        .collect()
}

fn project(doc: &Value, fields: &[String]) -> Value {
    let mut out = json!({});
    for f in fields {
        if let Some(v) = mango::get(doc, f) {
            let path = mango::path(f);
            let mut cur = &mut out;
            for (i, seg) in path.iter().enumerate() {
                if i + 1 == path.len() {
                    cur[seg.as_str()] = v.clone();
                } else {
                    if !cur[seg.as_str()].is_object() {
                        cur[seg.as_str()] = json!({});
                    }
                    cur = &mut cur[seg.as_str()];
                }
            }
        }
    }
    out
}

struct Db {
    registry: String,
    name: String,
    meta: Record,
}

impl Db {
    fn container(&self) -> String {
        format!(
            "{}/{}@{}",
            self.registry,
            self.name,
            self.meta.doc["created"].as_i64().unwrap_or(0)
        )
    }
}

impl Cloudant {
    // The last sequence is kept in state: a restored database must not reissue one, which a
    // fixed clock would.
    fn next_seq(&self, sb: &SandboxId) -> u64 {
        let now = (self.host.clock.now().unix_timestamp_nanos() / 1000) as u64;
        let mut s = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self.host.state.get(SEQ_NS, sb, "last");
        let last = (*s).max(saved.and_then(|v| v.as_u64()).unwrap_or(0));
        *s = (last + 1).max(now);
        self.host.state.put(SEQ_NS, sb, "last", json!(*s));
        *s
    }

    fn db(&self, sb: &SandboxId, registry: &str, name: &str) -> Result<Db, OpOutput> {
        let meta = self
            .kv
            .get(sb, registry, &Key::S(name.to_string()), None)
            .ok_or_else(no_db)?;
        Ok(Db {
            registry: registry.to_string(),
            name: name.to_string(),
            meta,
        })
    }

    fn docs(&self, sb: &SandboxId, db: &Db) -> Vec<Record> {
        let mut d = self.kv.all(sb, &db.container());
        d.sort_by(|a, b| match (&a.pk, &b.pk) {
            (Key::S(x), Key::S(y)) => x.cmp(y),
            _ => Ordering::Equal,
        });
        d
    }

    /// Writes one document. `rev` is the revision the client holds; `None` creates.
    fn save(
        &self,
        sb: &SandboxId,
        db: &Db,
        id: &str,
        rev: Option<String>,
        body: Value,
        delete: bool,
    ) -> Result<String, OpOutput> {
        if id.is_empty()
            || (id.starts_with('_') && !id.starts_with("_design/") && !id.starts_with("_local/"))
        {
            return Err(fail(
                400,
                "illegal_docid",
                "Only reserved document ids may start with underscore.",
            ));
        }
        if db.meta.doc["partitioned"] == true
            && !id.starts_with("_design/")
            && !delete
            && !id.split_once(':').is_some_and(|(p, k)| !p.is_empty() && !k.is_empty())
        {
            return Err(fail(
                400,
                "illegal_docid",
                "Doc id must be of form partition:id",
            ));
        }
        let mut body = body;
        let old = self
            .kv
            .get(sb, &db.container(), &Key::S(id.to_string()), None);
        if !delete {
            couch::merge_attachments(&mut body, old.as_ref(), rev.as_deref())?;
        }
        let seq = self.next_seq(sb);
        let out: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let o = out.clone();
        let w = Write {
            container: db.container(),
            pk: Key::S(id.to_string()),
            sk: None,
            decide: Box::new(move |old: Option<&Record>| -> Result<Change, OpOutput> {
                let current = old.map(|r| r.doc["rev"].as_str().unwrap_or_default().to_string());
                let was_deleted = old.is_some_and(|r| r.doc["deleted"] == true);
                let ok = match (&current, &rev) {
                    (None, None) => !delete,
                    (Some(_), None) => was_deleted && !delete,
                    (Some(c), Some(r)) => c == r && !was_deleted,
                    (None, Some(_)) => false,
                };
                if !ok {
                    return Err(if current.is_none() && delete {
                        fail(404, "not_found", "missing")
                    } else {
                        conflict()
                    });
                }
                let new_rev = rev_of(current.as_deref(), &body);
                *o.lock().unwrap_or_else(|e| e.into_inner()) = new_rev.clone();
                Ok(Change::Put {
                    doc: json!({
                        "body": if delete { json!({}) } else { body },
                        "rev": new_rev,
                        "deleted": delete,
                        "seq": seq,
                    }),
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        };
        match self.kv.write(sb, vec![w]) {
            Ok(_) => Ok(out.lock().unwrap_or_else(|e| e.into_inner()).clone()),
            Err(WriteError::Refused(_, e)) => Err(e),
            Err(WriteError::Store(e)) => Err(store(e)),
            Err(WriteError::Duplicate(_)) => Err(conflict()),
        }
    }

    fn info(&self, sb: &SandboxId, db: &Db) -> Value {
        let docs = self.docs(sb, db);
        let live_n = docs.iter().filter(|r| live(r)).count();
        let size: usize = docs.iter().map(Record::size).sum();
        let seq = docs
            .iter()
            .map(|r| r.doc["seq"].as_u64().unwrap_or(0))
            .max()
            .unwrap_or(0);
        json!({
            "db_name": db.name,
            "update_seq": seq_str(seq),
            "purge_seq": 0,
            "doc_count": live_n,
            "doc_del_count": docs.len() - live_n,
            "sizes": {"file": size, "external": size, "active": size},
            "disk_format_version": 8,
            "compact_running": false,
            "cluster": {"q": 16, "n": 3, "w": 2, "r": 2},
            "instance_start_time": "0",
            "props": if db.meta.doc["partitioned"] == true { json!({"partitioned": true}) } else { json!({}) },
        })
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Reply {
        let sb = &ctx.sandbox;
        let host = input.header("host").unwrap_or_default();
        let account = host.split('.').next().unwrap_or_default();
        let registry = format!("ibm-cloudant/{account}");
        let db_name = input.param("db").unwrap_or_default();
        let o = options(input);
        match op {
            "get_server_information" => Ok(OpOutput::json(json!({
                "couchdb": "Welcome",
                "version": "3.3.3",
                "vendor": {"name": "IBM Cloudant", "version": "8520", "variant": "paas"},
                "features": ["access-ready", "partitioned", "pluggable-storage-engines", "reshard", "scheduler"],
                "features_flags": [],
            }))),
            "get_up_information" => Ok(OpOutput::json(
                json!({"seeds": {}, "status": "ok"}),
            )),
            "head_up_information" => Ok(OpOutput::empty(200)),
            "get_uuids" => {
                let n = number(&o, "count").unwrap_or(1).min(1000);
                Ok(OpOutput::json(json!({
                    "uuids": (0..n).map(|_| self.host.ids.hex(32)).collect::<Vec<_>>()
                })))
            }
            "get_all_dbs" => {
                let mut names: Vec<String> = self
                    .kv
                    .all(sb, &registry)
                    .into_iter()
                    .filter_map(|r| match r.pk {
                        Key::S(n) => Some(n),
                        _ => None,
                    })
                    .collect();
                names.sort();
                let names = window(names, &o, |n| Value::String(n.clone()));
                Ok(OpOutput::json(json!(names)))
            }
            "post_dbs_info" => {
                let out: Vec<Value> = o
                    .get("keys")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|k| match self.db(sb, &registry, k) {
                        Ok(db) => json!({"key": k, "info": self.info(sb, &db)}),
                        Err(_) => json!({"key": k, "error": "not_found"}),
                    })
                    .collect();
                Ok(OpOutput::json(json!(out)))
            }
            "put_database" => {
                if !valid_db_name(db_name) {
                    return Err(fail(400, "illegal_database_name", format!(
                        "Name: '{db_name}'. Only lowercase characters (a-z), digits (0-9), and any of the characters _, $, (, ), +, -, and / are allowed. Must begin with a letter."
                    )));
                }
                let created = self.host.clock.now().unix_timestamp_nanos() as i64;
                let partitioned = flag(&o, "partitioned");
                let w = Write {
                    container: registry.clone(),
                    pk: Key::S(db_name.to_string()),
                    sk: None,
                    decide: Box::new(move |old: Option<&Record>| -> Result<Change, OpOutput> {
                        if old.is_some() {
                            return Err(fail(
                                412,
                                "file_exists",
                                "The database could not be created, the file already exists.",
                            ));
                        }
                        Ok(Change::Put {
                            doc: json!({"created": created, "partitioned": partitioned, "indexes": []}),
                            index: BTreeMap::new(),
                            expires: None,
                        })
                    }),
                };
                match self.kv.write(sb, vec![w]) {
                    Ok(_) => Ok(OpOutput::json_status(201, json!({"ok": true}))),
                    Err(WriteError::Refused(_, e)) => Err(e),
                    Err(WriteError::Store(e)) => Err(store(e)),
                    Err(WriteError::Duplicate(_)) => Err(conflict()),
                }
            }
            "get_database_information" => {
                let db = self.db(sb, &registry, db_name)?;
                Ok(OpOutput::json(self.info(sb, &db)))
            }
            "head_database" => {
                self.db(sb, &registry, db_name)
                    .map_err(|_| OpOutput::empty(404))?;
                Ok(OpOutput::empty(200))
            }
            "delete_database" => {
                let db = self.db(sb, &registry, db_name)?;
                self.kv.drop_container(sb, &db.container());
                self.kv
                    .drop_container(sb, &format!("{}/_local", db.container()));
                let w: Write<'_, OpOutput> = Write {
                    container: registry.clone(),
                    pk: Key::S(db_name.to_string()),
                    sk: None,
                    decide: Box::new(|_| Ok(Change::Delete)),
                };
                self.kv.write(sb, vec![w]).map_err(|_| no_db())?;
                Ok(OpOutput::json(json!({"ok": true})))
            }
            _ => {
                let db = self.db(sb, &registry, db_name)?;
                self.doc_op(sb, &db, op, input, &o)
            }
        }
    }

    fn doc_op(
        &self,
        sb: &SandboxId,
        db: &Db,
        op: &str,
        input: &OpInput,
        o: &Map<String, Value>,
    ) -> Reply {
        let mut doc_id = input.param("doc_id").unwrap_or_default().to_string();
        let design;
        let op = match couch::document_op(op) {
            Some(plain) => {
                design = format!("_design/{}", input.param("ddoc").unwrap_or_default());
                doc_id.clone_from(&design);
                plain
            }
            None => op,
        };
        let doc_id = doc_id.as_str();
        let get = |id: &str| {
            self.kv
                .get(sb, &db.container(), &Key::S(id.to_string()), None)
        };
        let split = |v: &Value| -> (Option<String>, Value, bool) {
            let mut body = v.as_object().cloned().unwrap_or_default();
            let rev = body
                .remove("_rev")
                .and_then(|r| r.as_str().map(str::to_string));
            let deleted = body.remove("_deleted") == Some(json!(true));
            body.retain(|k, _| !k.starts_with('_') || k == "_attachments");
            (rev, Value::Object(body), deleted)
        };
        match op {
            "post_document" => {
                let id = input.body["_id"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| self.host.ids.hex(32));
                let (rev, body, deleted) = split(&input.body);
                let rev = self.save(sb, db, &id, rev, body, deleted)?;
                Ok(
                    OpOutput::json_status(201, json!({"ok": true, "id": id, "rev": rev}))
                        .with_header("ETag", format!("\"{rev}\"")),
                )
            }
            "put_document" => {
                let (body_rev, body, deleted) = split(&input.body);
                let rev = body_rev
                    .or_else(|| input.query("rev").map(str::to_string))
                    .or_else(|| {
                        input
                            .header("if-match")
                            .map(|r| r.trim_matches('"').to_string())
                    });
                let rev = self.save(sb, db, doc_id, rev, body, deleted)?;
                Ok(
                    OpOutput::json_status(201, json!({"ok": true, "id": doc_id, "rev": rev}))
                        .with_header("ETag", format!("\"{rev}\"")),
                )
            }
            "delete_document" => {
                let rev = input.query("rev").map(str::to_string).or_else(|| {
                    input
                        .header("if-match")
                        .map(|r| r.trim_matches('"').to_string())
                });
                if get(doc_id).is_none_or(|r| !live(&r)) {
                    return Err(fail(
                        404,
                        "not_found",
                        if get(doc_id).is_some() {
                            "deleted"
                        } else {
                            "missing"
                        },
                    ));
                }
                let rev = self.save(sb, db, doc_id, rev, json!({}), true)?;
                Ok(OpOutput::json(
                    json!({"ok": true, "id": doc_id, "rev": rev}),
                ))
            }
            "get_document" | "head_document" => {
                let r = get(doc_id).ok_or_else(|| fail(404, "not_found", "missing"))?;
                if !live(&r) {
                    return Err(fail(404, "not_found", "deleted"));
                }
                if let Some(want) = input.query("rev") {
                    if r.doc["rev"] != want {
                        return Err(fail(404, "not_found", "missing"));
                    }
                }
                let rev = r.doc["rev"].as_str().unwrap_or_default().to_string();
                if input.header("if-none-match").map(|v| v.trim_matches('"')) == Some(rev.as_str())
                {
                    return Ok(OpOutput::empty(304).with_header("ETag", format!("\"{rev}\"")));
                }
                let out = if op == "head_document" {
                    OpOutput::empty(200)
                } else {
                    OpOutput::json(render(&r))
                };
                Ok(out.with_header("ETag", format!("\"{rev}\"")))
            }
            "post_all_docs" | "get_all_docs" => self.all_docs(sb, db, o, None),
            "post_bulk_docs" => {
                let mut out = Vec::new();
                for d in input.body["docs"].as_array().into_iter().flatten() {
                    let id = d["_id"]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| self.host.ids.hex(32));
                    let (rev, body, deleted) = split(d);
                    out.push(match self.save(sb, db, &id, rev, body, deleted) {
                        Ok(rev) => json!({"ok": true, "id": id, "rev": rev}),
                        Err(e) => {
                            let mut r = e.body_json();
                            r["id"] = json!(id);
                            r
                        }
                    });
                }
                Ok(OpOutput::json_status(201, json!(out)))
            }
            "post_bulk_get" => {
                let results: Vec<Value> = input.body["docs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|d| {
                        let id = d["id"].as_str().unwrap_or_default();
                        let want = d["rev"].as_str();
                        let doc = match get(id) {
                            Some(r) if want.is_none_or(|w| r.doc["rev"] == w) && (live(&r) || want.is_some()) => {
                                json!({"ok": render(&r)})
                            }
                            _ => json!({"error": {"id": id, "rev": want.unwrap_or("undefined"), "error": "not_found", "reason": "missing"}}),
                        };
                        json!({"id": id, "docs": [doc]})
                    })
                    .collect();
                Ok(OpOutput::json(json!({"results": results})))
            }
            "post_find" | "post_explain" => {
                self.find(sb, db, op == "post_explain", &input.body, None)
            }
            "post_index" => self.create_index(sb, db, &input.body),
            "get_indexes_information" => {
                let mut list = vec![
                    json!({"ddoc": null, "name": "_all_docs", "type": "special", "def": {"fields": [{"_id": "asc"}]}}),
                ];
                for i in db.meta.doc["indexes"].as_array().into_iter().flatten() {
                    list.push(json!({
                        "ddoc": i["ddoc"], "name": i["name"], "type": "json",
                        "def": i["def"], "partitioned": false,
                    }));
                }
                Ok(OpOutput::json(
                    json!({"total_rows": list.len(), "indexes": list}),
                ))
            }
            "delete_index" => {
                let ddoc = format!("_design/{}", input.param("ddoc").unwrap_or_default());
                let name = input.param("index").unwrap_or_default().to_string();
                let found = db.meta.doc["indexes"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|i| i["ddoc"] == ddoc.as_str() && i["name"] == name.as_str())
                });
                if !found {
                    return Err(fail(404, "not_found", "Index not found"));
                }
                self.update_indexes(sb, db, move |list| {
                    list.retain(|i| !(i["ddoc"] == ddoc.as_str() && i["name"] == name.as_str()))
                })?;
                Ok(OpOutput::json(json!({"ok": true})))
            }
            "post_changes" | "get_changes" => {
                let since = match o.get("since") {
                    Some(Value::String(s)) if s == "now" => u64::MAX,
                    Some(v) => seq_of(v),
                    None => 0,
                };
                let include = flag(o, "include_docs");
                let ids: Option<Vec<&str>> = input.body["doc_ids"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect());
                let selector = input.body.get("selector");
                let mut docs: Vec<Record> = self.docs(sb, db);
                let last = docs
                    .iter()
                    .map(|r| r.doc["seq"].as_u64().unwrap_or(0))
                    .max()
                    .unwrap_or(0);
                docs.retain(|r| r.doc["seq"].as_u64().unwrap_or(0) > since);
                docs.retain(|r| match (&ids, &r.pk) {
                    (Some(ids), Key::S(id)) => ids.contains(&id.as_str()),
                    _ => true,
                });
                if let Some(s) = selector {
                    docs.retain(|r| live(r) && mango::matches(s, &render(r)));
                }
                docs.sort_by_key(|r| r.doc["seq"].as_u64().unwrap_or(0));
                if flag(o, "descending") {
                    docs.reverse();
                }
                let total = docs.len();
                if let Some(l) = number(o, "limit") {
                    docs.truncate(l);
                }
                let results: Vec<Value> = docs
                    .iter()
                    .map(|r| {
                        let Key::S(id) = &r.pk else { return Value::Null };
                        let mut c = json!({"seq": seq_str(r.doc["seq"].as_u64().unwrap_or(0)), "id": id, "changes": [{"rev": r.doc["rev"]}]});
                        if !live(r) {
                            c["deleted"] = json!(true);
                        }
                        if include {
                            c["doc"] = render(r);
                        }
                        c
                    })
                    .collect();
                let last_seq = results
                    .last()
                    .map(|c| c["seq"].clone())
                    .unwrap_or_else(|| json!(seq_str(last.min(since))));
                Ok(OpOutput::json(json!({
                    "results": results,
                    "last_seq": last_seq,
                    "pending": total - results.len(),
                })))
            }
            other => self.couch_op(sb, db, other, input, o),
        }
    }

    fn all_docs(
        &self,
        sb: &SandboxId,
        db: &Db,
        o: &Map<String, Value>,
        prefix: Option<&str>,
    ) -> Reply {
        let get = |id: &str| {
            self.kv
                .get(sb, &db.container(), &Key::S(id.to_string()), None)
        };
                let include = flag(o, "include_docs");
                let row = |r: &Record| {
                    let Key::S(id) = &r.pk else {
                        return Value::Null;
                    };
                    let mut row = json!({"id": id, "key": id, "value": {"rev": r.doc["rev"]}});
                    if !live(r) {
                        row["value"]["deleted"] = json!(true);
                        row["doc"] = Value::Null;
                    } else if include {
                        row["doc"] = render(r);
                    }
                    row
                };
                let mut docs = self.docs(sb, db);
                if let Some(p) = prefix {
                    docs.retain(|r| couch::id_of(r).starts_with(p));
                }
                let total = docs.iter().filter(|r| live(r)).count();
                if let Some(keys) = o.get("keys").and_then(Value::as_array) {
                    let rows: Vec<Value> = keys
                        .iter()
                        .map(|k| match k.as_str().and_then(get) {
                            Some(r) => row(&r),
                            None => json!({"key": k, "error": "not_found"}),
                        })
                        .collect();
                    return Ok(OpOutput::json(json!({"total_rows": total, "rows": rows})));
                }
                let mut ids: Vec<Record> = docs.into_iter().filter(live).collect();
                if let Some(k) = o.get("key") {
                    ids.retain(|r| matches!(&r.pk, Key::S(id) if Some(id.as_str()) == k.as_str()));
                }
                let offset = number(o, "skip").unwrap_or(0);
                let rows = window(ids, o, |r| match &r.pk {
                    Key::S(id) => Value::String(id.clone()),
                    _ => Value::Null,
                });
                Ok(OpOutput::json(json!({
                    "total_rows": total,
                    "offset": offset,
                    "rows": rows.iter().map(row).collect::<Vec<_>>(),
                })))
    }

    fn update_indexes(
        &self,
        sb: &SandboxId,
        db: &Db,
        f: impl FnOnce(&mut Vec<Value>) + 'static,
    ) -> Result<(), OpOutput> {
        self.update_meta(sb, db, move |doc| {
            let mut list = doc["indexes"].as_array().cloned().unwrap_or_default();
            f(&mut list);
            doc["indexes"] = json!(list);
        })
    }

    fn update_meta(
        &self,
        sb: &SandboxId,
        db: &Db,
        f: impl FnOnce(&mut Value) + 'static,
    ) -> Result<(), OpOutput> {
        let w: Write<'_, OpOutput> = Write {
            container: db.registry.clone(),
            pk: Key::S(db.name.clone()),
            sk: None,
            decide: Box::new(move |old: Option<&Record>| {
                let Some(old) = old else { return Err(no_db()) };
                let mut doc = old.doc.clone();
                f(&mut doc);
                Ok(Change::Put {
                    doc,
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        };
        self.apply(sb, w)
    }

    fn put_raw(&self, sb: &SandboxId, container: &str, id: &str, doc: Value) -> Result<(), OpOutput> {
        let w: Write<'_, OpOutput> = Write {
            container: container.to_string(),
            pk: Key::S(id.to_string()),
            sk: None,
            decide: Box::new(move |_| {
                Ok(Change::Put {
                    doc,
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        };
        self.apply(sb, w)
    }

    fn remove_raw(&self, sb: &SandboxId, container: &str, id: &str) -> Result<(), OpOutput> {
        let w: Write<'_, OpOutput> = Write {
            container: container.to_string(),
            pk: Key::S(id.to_string()),
            sk: None,
            decide: Box::new(|_| Ok(Change::Delete)),
        };
        self.apply(sb, w)
    }

    fn apply(&self, sb: &SandboxId, w: Write<'_, OpOutput>) -> Result<(), OpOutput> {
        match self.kv.write(sb, vec![w]) {
            Ok(_) => Ok(()),
            Err(WriteError::Refused(_, e)) => Err(e),
            Err(WriteError::Store(e)) => Err(store(e)),
            Err(WriteError::Duplicate(_)) => Err(conflict()),
        }
    }

    fn create_index(&self, sb: &SandboxId, db: &Db, b: &Value) -> Reply {
        if b["type"].as_str().is_some_and(|t| t != "json") {
            return Err(fail(
                400,
                "invalid_index",
                "Only json indexes are supported.",
            ));
        }
        let fields = sort_fields(&b["index"]["fields"]);
        if fields.is_empty() {
            return Err(fail(
                400,
                "invalid_index",
                "Index fields must be a non-empty array.",
            ));
        }
        let def = json!({"fields": fields.iter().map(|(f, d)| json!({f: if *d { "desc" } else { "asc" }})).collect::<Vec<_>>()});
        let mut def = def;
        if let Some(p) = b["index"].get("partial_filter_selector") {
            mango::validate(p).map_err(|e| fail(400, "invalid_index", e))?;
            def["partial_filter_selector"] = p.clone();
        }
        let digest: String = sha2::Sha256::digest(def.to_string().as_bytes())
            .iter()
            .take(20)
            .map(|x| format!("{x:02x}"))
            .collect();
        let name = b["name"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| digest.clone());
        let ddoc = match b["ddoc"].as_str() {
            Some(d) if d.starts_with("_design/") => d.to_string(),
            Some(d) => format!("_design/{d}"),
            None => format!("_design/{digest}"),
        };
        let exists = db.meta.doc["indexes"].as_array().is_some_and(|a| {
            a.iter()
                .any(|i| i["ddoc"] == ddoc.as_str() && i["name"] == name.as_str())
        });
        if !exists {
            let entry = json!({"ddoc": ddoc, "name": name, "def": def});
            self.update_indexes(sb, db, move |list| list.push(entry))?;
        }
        Ok(OpOutput::json(json!({
            "result": if exists { "exists" } else { "created" },
            "id": ddoc,
            "name": name,
        })))
    }

    fn find(
        &self,
        sb: &SandboxId,
        db: &Db,
        explain: bool,
        b: &Value,
        prefix: Option<&str>,
    ) -> Reply {
        let selector = b.get("selector").ok_or_else(|| {
            fail(
                400,
                "missing_required_key",
                "Missing required key: selector",
            )
        })?;
        mango::validate(selector).map_err(|e| fail(400, "invalid_operator", e))?;
        let sort = sort_fields(&b["sort"]);
        let indexes: Vec<Value> = db.meta.doc["indexes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let usable = |i: &&Value| {
            let f = sort_fields(&i["def"]["fields"]);
            sort.iter().all(|(s, _)| f.iter().any(|(x, _)| x == s))
                && (sort.is_empty() || f.first().map(|x| &x.0) == sort.first().map(|x| &x.0))
        };
        let index = match b["use_index"].as_str().or(b["use_index"][1].as_str()) {
            Some(n) => indexes
                .iter()
                .find(|i| i["name"] == n || i["ddoc"].as_str().is_some_and(|d| d.ends_with(n))),
            None if sort.is_empty() => indexes.iter().find(|i| {
                sort_fields(&i["def"]["fields"])
                    .first()
                    .is_some_and(|(f, _)| selector.get(f).is_some())
            }),
            None => indexes.iter().find(usable),
        };
        if !sort.is_empty() && index.is_none_or(|i| !usable(&i)) {
            return Err(fail(
                400,
                "no_usable_index",
                "No index exists for this sort, try indexing by the sort field.",
            ));
        }
        if sort.windows(2).any(|w| w[0].1 != w[1].1) {
            return Err(fail(
                400,
                "unsupported_mixed_sort",
                "Sorts currently only support a single direction for all fields.",
            ));
        }
        let limit = b["limit"].as_u64().map_or(25, |n| n as usize);
        let skip = b["skip"].as_u64().unwrap_or(0) as usize;
        if explain {
            return Ok(OpOutput::json(json!({
                "dbname": db.name,
                "index": index.cloned().unwrap_or(json!({"ddoc": null, "name": "_all_docs", "type": "special", "def": {"fields": [{"_id": "asc"}]}})),
                "selector": selector,
                "opts": {"limit": limit, "skip": skip, "sort": b["sort"], "fields": b.get("fields").cloned().unwrap_or(json!("all_fields"))},
                "limit": limit,
                "skip": skip,
                "fields": b.get("fields").cloned().unwrap_or(json!("all_fields")),
            })));
        }
        let index_fields: Vec<String> = index
            .map(|i| {
                sort_fields(&i["def"]["fields"])
                    .into_iter()
                    .map(|(f, _)| f)
                    .collect()
            })
            .unwrap_or_default();
        let partial = index
            .and_then(|i| i["def"].get("partial_filter_selector"))
            .cloned();
        let mut docs: Vec<Value> = self
            .docs(sb, db)
            .iter()
            .filter(|r| live(r) && prefix.is_none_or(|p| couch::id_of(r).starts_with(p)))
            .map(render)
            .filter(|d| !matches!(d["_id"].as_str(), Some(id) if id.starts_with("_design/") || id.starts_with("_local/")))
            .filter(|d| index_fields.iter().all(|f| mango::get(d, f).is_some()))
            .filter(|d| partial.as_ref().is_none_or(|p| mango::matches(p, d)))
            .filter(|d| mango::matches(selector, d))
            .collect();
        if !sort.is_empty() {
            let desc = sort[0].1;
            docs.sort_by(|a, b| {
                for (f, _) in &sort {
                    let o = mango::collate(
                        mango::get(a, f).unwrap_or(&Value::Null),
                        mango::get(b, f).unwrap_or(&Value::Null),
                    );
                    if o != Ordering::Equal {
                        return if desc { o.reverse() } else { o };
                    }
                }
                let o = a["_id"].as_str().cmp(&b["_id"].as_str());
                if desc {
                    o.reverse()
                } else {
                    o
                }
            });
        }
        let start = b["bookmark"]
            .as_str()
            .filter(|s| !s.is_empty() && *s != "nil")
            .and_then(|s| B64.decode(s).ok())
            .and_then(|v| String::from_utf8(v).ok())
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let end = (start + skip + limit).min(docs.len());
        let page: Vec<Value> = docs
            .get((start + skip).min(docs.len())..end)
            .unwrap_or_default()
            .to_vec();
        let fields: Option<Vec<String>> = b["fields"].as_array().map(|f| {
            f.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
        let page: Vec<Value> = match fields {
            Some(f) => page.iter().map(|d| project(d, &f)).collect(),
            None => page,
        };
        let mut out = json!({"docs": page, "bookmark": B64.encode(end.to_string())});
        if index.is_none() {
            out["warning"] =
                json!("No matching index found, create an index to optimize query time.");
        }
        if b["execution_stats"] == true {
            out["execution_stats"] = json!({
                "total_keys_examined": 0,
                "total_docs_examined": docs.len(),
                "total_quorum_docs_examined": 0,
                "results_returned": out["docs"].as_array().map_or(0, Vec::len),
                "execution_time_ms": 0.1,
            });
        }
        Ok(OpOutput::json(out))
    }
}

/// Applies `start_key`, `end_key`, `inclusive_end`, `descending`, `skip` and `limit` to rows
/// already in key order.
fn window<T>(mut rows: Vec<T>, o: &Map<String, Value>, key: impl Fn(&T) -> Value) -> Vec<T> {
    let desc = flag(o, "descending");
    if desc {
        rows.reverse();
    }
    let raw = |a: &Value, b: &Value| a.as_str().cmp(&b.as_str());
    let before = |k: &Value, bound: &Value| {
        if desc {
            raw(k, bound) == Ordering::Greater
        } else {
            raw(k, bound) == Ordering::Less
        }
    };
    if let Some(s) = o.get("start_key") {
        rows.retain(|r| !before(&key(r), s));
    }
    if let Some(e) = o.get("end_key") {
        let inclusive = o
            .get("inclusive_end")
            .is_none_or(|v| v != false && v != "false");
        rows.retain(|r| {
            let k = key(r);
            !before(e, &k) && (inclusive || raw(&k, e) != Ordering::Equal)
        });
    }
    let skip = number(o, "skip").unwrap_or(0);
    let limit = number(o, "limit").unwrap_or(usize::MAX);
    rows.into_iter().skip(skip).take(limit).collect()
}

trait BodyJson {
    fn body_json(&self) -> Value;
}

impl BodyJson for OpOutput {
    fn body_json(&self) -> Value {
        match &self.body {
            mcle_sdk::Body::Json(v) => v.clone(),
            _ => Value::Null,
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cloudant {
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
        Ok(self.handle(ctx, meta.name, &input).unwrap_or_else(|e| e))
    }
}
