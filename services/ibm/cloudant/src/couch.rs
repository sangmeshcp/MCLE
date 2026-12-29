//! Design and local documents, attachments, partitions, database security and replication
//! diffs.

use crate::{fail, live, render, Cloudant, Db, Reply};
use base64::Engine as _;
use mcle_engine_kvdoc::{Key, Record};
use mcle_sdk::{Body, OpInput, OpOutput, SandboxId};
use serde_json::{json, Map, Value};
use sha2::Digest;

const STD: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The design document operation a `_design/{ddoc}` route maps onto.
pub(crate) fn document_op(op: &str) -> Option<&'static str> {
    Some(match op {
        "get_design_document" => "get_document",
        "head_design_document" => "head_document",
        "put_design_document" => "put_document",
        "delete_design_document" => "delete_document",
        _ => return None,
    })
}

pub(crate) fn id_of(r: &Record) -> &str {
    match &r.pk {
        Key::S(id) => id,
        _ => "",
    }
}

fn missing() -> OpOutput {
    fail(404, "not_found", "missing")
}

/// Attachment metadata as reads return it: the data itself is replaced by `stub`.
pub(crate) fn stubs(attachments: &Value) -> Value {
    let mut out = attachments.clone();
    for a in out.as_object_mut().into_iter().flat_map(Map::values_mut) {
        if let Some(m) = a.as_object_mut() {
            m.remove("data");
            m.insert("stub".into(), json!(true));
        }
    }
    out
}

fn attachment(content_type: &str, data: &[u8], revpos: u64) -> Value {
    let digest = STD.encode(sha2::Sha256::digest(data));
    json!({"content_type": content_type, "data": STD.encode(data), "length": data.len(),
        "digest": format!("sha256-{digest}"), "revpos": revpos})
}

fn revpos(rev: Option<&str>) -> u64 {
    rev.and_then(|r| r.split('-').next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0)
        + 1
}

/// Resolves a written document's `_attachments` against the stored ones: a stub keeps the
/// stored attachment, inline data adds one, and anything left out is dropped.
pub(crate) fn merge_attachments(
    body: &mut Value,
    old: Option<&Record>,
    rev: Option<&str>,
) -> Result<(), OpOutput> {
    let Some(wanted) = body.get("_attachments").and_then(Value::as_object).cloned() else {
        return Ok(());
    };
    let mut out = Map::new();
    for (name, a) in wanted {
        if a["stub"] == true {
            let kept = old
                .map(|r| r.doc["body"]["_attachments"][&name].clone())
                .filter(|v| !v.is_null())
                .ok_or_else(|| {
                    fail(
                        412,
                        "missing_stub",
                        format!("Invalid attachment stub {name}"),
                    )
                })?;
            out.insert(name, kept);
        } else {
            let data = a["data"]
                .as_str()
                .and_then(|d| STD.decode(d).ok())
                .ok_or_else(|| fail(400, "bad_request", "Attachment data must be base64"))?;
            let kind = a["content_type"]
                .as_str()
                .unwrap_or("application/octet-stream");
            out.insert(name, attachment(kind, &data, revpos(rev)));
        }
    }
    body["_attachments"] = Value::Object(out);
    Ok(())
}

impl Cloudant {
    pub(crate) fn couch_op(
        &self,
        sb: &SandboxId,
        db: &Db,
        op: &str,
        input: &OpInput,
        o: &Map<String, Value>,
    ) -> Reply {
        let get = |id: &str| {
            self.kv
                .get(sb, &db.container(), &Key::S(id.to_string()), None)
        };
        match op {
            "get_attachment" | "head_attachment" | "put_attachment" | "delete_attachment" => {
                let id = input.param("doc_id").unwrap_or_default();
                let name = input.param("attachment_name").unwrap_or_default();
                let found = get(id);
                let current = found.as_ref().filter(|r| live(r));
                if matches!(op, "get_attachment" | "head_attachment") {
                    let a = current
                        .map(|r| r.doc["body"]["_attachments"][name].clone())
                        .filter(|v| !v.is_null())
                        .ok_or_else(|| fail(404, "not_found", "Document is missing attachment"))?;
                    let data = a["data"]
                        .as_str()
                        .and_then(|d| STD.decode(d).ok())
                        .unwrap_or_default();
                    let out = OpOutput {
                        status: 200,
                        headers: Vec::new(),
                        body: if op == "get_attachment" {
                            Body::Bytes {
                                content_type: a["content_type"]
                                    .as_str()
                                    .unwrap_or_default()
                                    .to_string(),
                                data: data.into(),
                            }
                        } else {
                            Body::Empty
                        },
                    };
                    return Ok(out.with_header(
                        "ETag",
                        format!("\"{}\"", a["digest"].as_str().unwrap_or_default()),
                    ));
                }
                let rev = input.query("rev").map(str::to_string).or_else(|| {
                    input
                        .header("if-match")
                        .map(|r| r.trim_matches('"').to_string())
                });
                let mut body = current.map_or(json!({}), |r| r.doc["body"].clone());
                if op == "put_attachment" {
                    let kind = input
                        .header("content-type")
                        .unwrap_or("application/octet-stream");
                    // The Cloudant SDKs compress request bodies.
                    let data = match input.header("content-encoding") {
                        Some("gzip") => mcle_wire_gzip::gunzip(&input.raw, 64 << 20)
                            .map_err(|e| fail(400, "bad_request", e.to_string()))?,
                        _ => input.raw.to_vec(),
                    };
                    body["_attachments"][name] = attachment(kind, &data, revpos(rev.as_deref()));
                } else if body["_attachments"]
                    .as_object_mut()
                    .and_then(|m| m.remove(name))
                    .is_none()
                {
                    return Err(fail(404, "not_found", "Document is missing attachment"));
                }
                let rev = self.save(sb, db, id, rev, body, false)?;
                let status = if op == "put_attachment" { 201 } else { 200 };
                Ok(OpOutput::json_status(
                    status,
                    json!({"ok": true, "id": id, "rev": rev}),
                ))
            }
            "get_local_document"
            | "head_local_document"
            | "put_local_document"
            | "delete_local_document" => {
                let id = format!("_local/{}", input.param("doc_id").unwrap_or_default());
                let local = format!("{}/_local", db.container());
                let found = self.kv.get(sb, &local, &Key::S(id.clone()), None);
                match op {
                    "put_local_document" => {
                        let n = found
                            .as_ref()
                            .and_then(|r| r.doc["n"].as_u64())
                            .unwrap_or(0)
                            + 1;
                        let mut body = input.body.clone();
                        if let Some(m) = body.as_object_mut() {
                            m.retain(|k, _| !k.starts_with('_'));
                        }
                        self.put_raw(sb, &local, &id, json!({"body": body, "n": n}))?;
                        Ok(OpOutput::json_status(
                            201,
                            json!({"ok": true, "id": id, "rev": format!("0-{n}")}),
                        ))
                    }
                    "delete_local_document" => {
                        found.ok_or_else(missing)?;
                        self.remove_raw(sb, &local, &id)?;
                        Ok(OpOutput::json(json!({"ok": true, "id": id, "rev": "0-0"})))
                    }
                    _ => {
                        let r = found.ok_or_else(missing)?;
                        if op == "head_local_document" {
                            return Ok(OpOutput::empty(200));
                        }
                        let mut out = r.doc["body"].clone();
                        out["_id"] = json!(id);
                        out["_rev"] = json!(format!("0-{}", r.doc["n"]));
                        Ok(OpOutput::json(out))
                    }
                }
            }
            "get_security" => Ok(OpOutput::json(
                db.meta.doc.get("security").cloned().unwrap_or(json!({})),
            )),
            "put_security" => {
                let body = input.body.clone();
                if !body.is_object() {
                    return Err(fail(400, "bad_request", "Security must be an object"));
                }
                self.update_meta(sb, db, move |doc| doc["security"] = body)?;
                Ok(OpOutput::json(json!({"ok": true})))
            }
            "post_design_docs" => {
                let include = o.get("include_docs") == Some(&json!(true));
                let docs = self.docs(sb, db);
                let total = docs.iter().filter(|r| live(r)).count();
                let rows: Vec<Value> = docs
                    .iter()
                    .filter(|r| live(r) && id_of(r).starts_with("_design/"))
                    .map(|r| {
                        let mut row = json!({"id": id_of(r), "key": id_of(r),
                            "value": {"rev": r.doc["rev"]}});
                        if include {
                            row["doc"] = render(r);
                        }
                        row
                    })
                    .collect();
                Ok(OpOutput::json(
                    json!({"total_rows": total, "offset": 0, "rows": rows}),
                ))
            }
            "post_all_docs_queries" => {
                let mut results = Vec::new();
                for q in input.body["queries"].as_array().into_iter().flatten() {
                    let options = q.as_object().cloned().unwrap_or_default();
                    let out = self.all_docs(sb, db, &options, None)?;
                    results.push(match out.body {
                        Body::Json(v) => v,
                        _ => Value::Null,
                    });
                }
                Ok(OpOutput::json(json!({"results": results})))
            }
            "get_partition_information"
            | "post_partition_all_docs"
            | "post_partition_find"
            | "post_partition_explain" => {
                if db.meta.doc["partitioned"] != true {
                    return Err(fail(400, "bad_request", "database is not partitioned"));
                }
                let key = input.param("partition_key").unwrap_or_default();
                let prefix = format!("{key}:");
                match op {
                    "post_partition_all_docs" => self.all_docs(sb, db, o, Some(&prefix)),
                    "get_partition_information" => {
                        let docs: Vec<Record> = self
                            .docs(sb, db)
                            .into_iter()
                            .filter(|r| id_of(r).starts_with(&prefix))
                            .collect();
                        let n = docs.iter().filter(|r| live(r)).count();
                        let size: usize = docs.iter().map(Record::size).sum();
                        Ok(OpOutput::json(json!({"db_name": db.name, "partition": key,
                            "doc_count": n, "doc_del_count": docs.len() - n,
                            "sizes": {"active": size, "external": size}})))
                    }
                    _ => self.find(
                        sb,
                        db,
                        op == "post_partition_explain",
                        &input.body,
                        Some(&prefix),
                    ),
                }
            }
            "post_revs_diff" => {
                let mut out = Map::new();
                for (id, revs) in input.body.as_object().into_iter().flatten() {
                    let have = get(id).map(|r| r.doc["rev"].clone());
                    let absent: Vec<&Value> = revs
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|r| Some(*r) != have.as_ref())
                        .collect();
                    if !absent.is_empty() {
                        out.insert(id.clone(), json!({"missing": absent}));
                    }
                }
                Ok(OpOutput::json(Value::Object(out)))
            }
            o => Err(fail(
                501,
                "not_implemented",
                format!("{o} is not implemented"),
            )),
        }
    }
}
