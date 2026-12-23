#![forbid(unsafe_code)]

mod ddl;
#[path = "../gen/mod.rs"]
pub mod gen;
mod sql;

use base64::Engine as _;
use ddl::{Ddl, Schema};
use mcle_cloud_oci::ocid::{self, Kind, Ocids, WORK_REQUEST};
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Record, Write, WriteError};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use sql::{Env, Expr, Stmt};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

static TABLE: Kind =
    Kind::new("Table", "Tables", "tableNameOrId", "nosqltable", "ACTIVE").with_entity("TABLE");

/// Tables are OCID records holding their schema and indexes; each table's rows are a kvdoc
/// container keyed by the shard key and the full primary key.
const VERSION_NS: &str = "_aux.nosql-version";

pub struct NoSql {
    ocids: Ocids,
    kv: KvdocEngine,
    host: Host,
    seq: Mutex<i64>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(NoSql {
        ocids: Ocids::new(host),
        kv: KvdocEngine::new(host),
        host: host.clone(),
        seq: Mutex::new(0),
    })
}

fn invalid(msg: impl Into<String>) -> CloudError {
    ocid::invalid(msg)
}

fn rows_of(table: &Value) -> String {
    format!("oci-nosql/{}", table["id"].as_str().unwrap_or_default())
}

fn schema_of(table: &Value) -> Result<Schema, CloudError> {
    ddl::from_json(&table["schema"])
        .map_err(|e| CloudError::internal(format!("stored schema: {e}")))
}

/// The table as the API shows it, without the facade's bookkeeping.
fn render(t: &Value) -> Value {
    let mut t = t.clone();
    if let Some(o) = t.as_object_mut() {
        o.remove("indexes");
    }
    t
}

fn summary(t: &Value) -> Value {
    let mut s = render(t);
    if let Some(o) = s.as_object_mut() {
        o.remove("schema");
        o.remove("ddlStatement");
    }
    s
}

fn index_json(t: &Value, i: &Value) -> Value {
    json!({
        "name": i["name"],
        "compartmentId": t["compartmentId"],
        "tableName": t["name"],
        "tableId": t["id"],
        "keys": i["keys"],
        "lifecycleState": "ACTIVE",
        "lifecycleDetails": null,
    })
}

/// A row in the table's current column order; columns added later read as null.
fn view(schema: &Schema, doc: &Value) -> Map<String, Value> {
    schema
        .columns
        .iter()
        .map(|c| {
            (
                c.name.clone(),
                doc["value"].get(&c.name).cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
}

fn version_of(r: &Record) -> Value {
    r.doc["version"].clone()
}

fn usage() -> Value {
    json!({"readUnitsConsumed": 1, "writeUnitsConsumed": 1})
}

impl NoSql {
    fn now_secs(&self) -> i64 {
        self.host.clock.now().unix_timestamp()
    }

    fn live(&self, r: &Record) -> bool {
        r.expires.is_none_or(|e| e > self.now_secs())
    }

    // Kept in state so that restored rows cannot see a version twice, as under a fixed clock.
    fn next_version(&self, sb: &SandboxId) -> String {
        let now = (self.host.clock.now().unix_timestamp_nanos() / 1000) as i64;
        let mut s = self.seq.lock().unwrap_or_else(|e| e.into_inner());
        let saved = self.host.state.get(VERSION_NS, sb, "last");
        let last = (*s).max(saved.and_then(|v| v.as_i64()).unwrap_or(0));
        *s = (last + 1).max(now);
        self.host.state.put(VERSION_NS, sb, "last", json!(*s));
        B64.encode(s.to_be_bytes())
    }

    fn table(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        name_or_id: &str,
    ) -> Result<Value, CloudError> {
        if name_or_id.starts_with("ocid1.") {
            let t = self.ocids.get(ctx, &TABLE, name_or_id)?;
            return Ok(t);
        }
        let comp = input
            .query("compartmentId")
            .or_else(|| input.body["compartmentId"].as_str())
            .ok_or_else(|| invalid("compartmentId is required when the table is given by name"))?;
        self.ocids
            .all(ctx, &TABLE, Some(comp))
            .into_iter()
            .find(|t| {
                t["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name_or_id))
            })
            .ok_or_else(|| ocid::not_found("Table", name_or_id))
    }

    fn rows(&self, ctx: &RequestContext, t: &Value) -> Vec<Record> {
        let schema = schema_of(t).ok();
        let mut rows: Vec<Record> = self
            .kv
            .all(&ctx.sandbox, &rows_of(t))
            .into_iter()
            .filter(|r| self.live(r))
            .collect();
        if let Some(s) = schema {
            let key = |r: &Record| -> Vec<Value> {
                s.primary
                    .iter()
                    .map(|c| r.doc["value"][c].clone())
                    .collect()
            };
            rows.sort_by(|a, b| {
                let (x, y) = (key(a), key(b));
                x.iter()
                    .zip(&y)
                    .map(|(p, q)| sql::order(p, q))
                    .find(|o| *o != Ordering::Equal)
                    .unwrap_or(Ordering::Equal)
            });
        }
        rows
    }

    /// Fills generated columns: identity values count up from the largest in the table.
    fn generate(
        &self,
        ctx: &RequestContext,
        t: &Value,
        schema: &Schema,
        row: &mut Map<String, Value>,
    ) -> Option<Value> {
        let mut generated = None;
        for c in &schema.columns {
            if !row.get(&c.name).is_none_or(Value::is_null) {
                continue;
            }
            if c.identity {
                let max = self
                    .rows(ctx, t)
                    .iter()
                    .filter_map(|r| r.doc["value"][&c.name].as_i64())
                    .max()
                    .unwrap_or(0);
                row.insert(c.name.clone(), json!(max + 1));
                generated = Some(json!(max + 1));
            } else if c.uuid && c.generated {
                let u = self.host.ids.uuid().to_string();
                row.insert(c.name.clone(), json!(u));
                generated = Some(json!(u));
            }
        }
        generated
    }

    /// Writes one row. `option` is `IF_ABSENT`, `IF_PRESENT` or empty; `if_version` must
    /// match the current version when given. Returns the new version (null when the
    /// condition failed) and the row as it was.
    #[allow(clippy::too_many_arguments)]
    fn put_row(
        &self,
        ctx: &RequestContext,
        t: &Value,
        schema: &Schema,
        row: Map<String, Value>,
        option: &str,
        if_version: Option<String>,
        ttl_hours: Option<u64>,
    ) -> Result<(Option<String>, Option<Record>), CloudError> {
        // An update can copy a JSON column into itself, one level deeper each time.
        if too_deep(row.values()) {
            return Err(invalid("The row exceeds the maximum nesting depth"));
        }
        let (shard, key) = schema.key_of(&row).map_err(invalid)?;
        let version = self.next_version(&ctx.sandbox);
        let expires = ttl_hours
            .filter(|h| *h > 0)
            .map(|h| self.now_secs() + h as i64 * 3600);
        let outcome: Arc<Mutex<(bool, Option<Record>)>> = Arc::new(Mutex::new((false, None)));
        let out = outcome.clone();
        let now = self.now_secs();
        let option = option.to_string();
        let v = version.clone();
        let w = Write {
            container: rows_of(t),
            pk: Key::S(shard.to_string()),
            sk: Some(Key::S(key.to_string())),
            decide: Box::new(move |old: Option<&Record>| -> Result<Change, CloudError> {
                let old = old.filter(|r| r.expires.is_none_or(|e| e > now));
                let ok = match option.as_str() {
                    "IF_ABSENT" => old.is_none(),
                    "IF_PRESENT" => old.is_some(),
                    _ => true,
                } && if_version
                    .as_ref()
                    .is_none_or(|want| old.is_some_and(|r| r.doc["version"] == want.as_str()));
                *out.lock().unwrap_or_else(|e| e.into_inner()) = (ok, old.cloned());
                if !ok {
                    return Ok(Change::Keep);
                }
                Ok(Change::Put {
                    doc: json!({"value": row, "version": v}),
                    index: BTreeMap::new(),
                    expires,
                })
            }),
        };
        match self.kv.write(&ctx.sandbox, vec![w]) {
            Ok(_) => {}
            Err(WriteError::Refused(_, e)) | Err(WriteError::Store(e)) => return Err(e),
            Err(WriteError::Duplicate(_)) => return Err(invalid("duplicate write")),
        }
        let (ok, old) = outcome.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok((ok.then_some(version), old))
    }

    fn delete_row(
        &self,
        ctx: &RequestContext,
        t: &Value,
        schema: &Schema,
        key_row: &Map<String, Value>,
        if_version: Option<String>,
    ) -> Result<(bool, Option<Record>), CloudError> {
        let (shard, key) = schema.key_of(key_row).map_err(invalid)?;
        let outcome: Arc<Mutex<(bool, Option<Record>)>> = Arc::new(Mutex::new((false, None)));
        let out = outcome.clone();
        let now = self.now_secs();
        let w = Write {
            container: rows_of(t),
            pk: Key::S(shard.to_string()),
            sk: Some(Key::S(key.to_string())),
            decide: Box::new(move |old: Option<&Record>| -> Result<Change, CloudError> {
                let old = old.filter(|r| r.expires.is_none_or(|e| e > now));
                let ok = old.is_some()
                    && if_version
                        .as_ref()
                        .is_none_or(|want| old.is_some_and(|r| r.doc["version"] == want.as_str()));
                *out.lock().unwrap_or_else(|e| e.into_inner()) = (ok, old.cloned());
                Ok(if ok { Change::Delete } else { Change::Keep })
            }),
        };
        match self.kv.write(&ctx.sandbox, vec![w]) {
            Ok(_) => {}
            Err(WriteError::Refused(_, e)) | Err(WriteError::Store(e)) => return Err(e),
            Err(WriteError::Duplicate(_)) => return Err(invalid("duplicate write")),
        }
        let r = outcome.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Ok(r)
    }

    fn key_from_query(
        &self,
        schema: &Schema,
        input: &OpInput,
    ) -> Result<Map<String, Value>, CloudError> {
        let mut row = Map::new();
        for (k, v) in input.query.iter().filter(|(k, _)| k == "key") {
            let _ = k;
            let (col, val) = v
                .split_once(':')
                .ok_or_else(|| invalid(format!("Invalid key {v}; expected column:value")))?;
            let c = schema
                .column(col)
                .ok_or_else(|| invalid(format!("{col} is not a column of the table")))?;
            let val =
                c.ty.parse_key(val)
                    .ok_or_else(|| invalid(format!("Invalid value {val} for column {col}")))?;
            row.insert(c.name.clone(), val);
        }
        if let Some(k) = schema.primary.iter().find(|k| !row.contains_key(*k)) {
            return Err(invalid(format!(
                "The key must include primary key column {k}"
            )));
        }
        Ok(row)
    }

    fn ttl_hours(schema: &Schema, b: &Value) -> Option<u64> {
        if b["isTtlUseTableDefault"] == true || b.get("ttl").is_none_or(Value::is_null) {
            return schema.ttl_hours;
        }
        b["ttl"].as_u64().map(|d| d * 24)
    }

    fn row_json(&self, schema: &Schema, r: &Record) -> Value {
        Value::Object(view(schema, &r.doc))
    }

    fn expiry(r: &Record) -> Value {
        r.expires
            .and_then(|e| time::OffsetDateTime::from_unix_timestamp(e).ok())
            .map_or(Value::Null, |t| json!(mcle_cloud_oci::ts(t)))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let name_or_id = input.param("tableNameOrId").unwrap_or_default();
        match op {
            "CreateTable" => {
                let stmt = b["ddlStatement"]
                    .as_str()
                    .ok_or_else(|| invalid("ddlStatement is required"))?;
                let comp = b["compartmentId"]
                    .as_str()
                    .ok_or_else(|| invalid("compartmentId is required"))?;
                let Ddl::Create {
                    name,
                    if_not_exists,
                    schema,
                } = ddl::parse(stmt).map_err(invalid)?
                else {
                    return Err(invalid("CreateTable needs a CREATE TABLE statement"));
                };
                let given = b["name"].as_str().unwrap_or(&name);
                if !given.eq_ignore_ascii_case(&name) {
                    return Err(invalid(format!(
                        "The table name {given} does not match the statement's {name}"
                    )));
                }
                if let Some(t) = self
                    .ocids
                    .all(ctx, &TABLE, Some(comp))
                    .into_iter()
                    .find(|t| {
                        t["name"]
                            .as_str()
                            .is_some_and(|n| n.eq_ignore_ascii_case(&name))
                    })
                {
                    if !if_not_exists {
                        return Err(CloudError::new(
                            ErrorKind::Conflict,
                            format!("Table {name} already exists"),
                        )
                        .with_code("TableAlreadyExists"));
                    }
                    let wr = self.ocids.work_request(ctx, &TABLE, "CREATED", &t)?;
                    return Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr));
                }
                let mut body = Map::new();
                for k in [
                    "compartmentId",
                    "freeformTags",
                    "definedTags",
                    "isAutoReclaimable",
                ] {
                    if let Some(v) = b.get(k) {
                        body.insert(k.into(), v.clone());
                    }
                }
                body.insert("name".into(), json!(name));
                body.insert("ddlStatement".into(), json!(stmt));
                body.insert("schema".into(), schema.to_json());
                body.insert(
                    "tableLimits".into(),
                    b.get("tableLimits").cloned().unwrap_or(json!({
                        "maxReadUnits": 50, "maxWriteUnits": 50, "maxStorageInGBs": 25, "capacityMode": "PROVISIONED"
                    })),
                );
                body.insert("timeUpdated".into(), json!(self.ocids.now()));
                body.insert("isMultiRegion".into(), json!(false));
                body.insert("schemaState".into(), json!("MUTABLE"));
                body.insert("indexes".into(), json!([]));
                let t = self.ocids.create(ctx, &TABLE, body)?;
                let wr = self.ocids.work_request(ctx, &TABLE, "CREATED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ListTables" => {
                let mut items: Vec<Value> =
                    self.ocids.all(ctx, &TABLE, input.query("compartmentId"));
                if let Some(n) = input.query("name") {
                    items.retain(|t| {
                        t["name"]
                            .as_str()
                            .is_some_and(|x| x.eq_ignore_ascii_case(n))
                    });
                }
                if let Some(s) = input.query("lifecycleState").filter(|s| *s != "ALL") {
                    items.retain(|t| t["lifecycleState"] == s);
                }
                items.sort_by(|a, b| a["timeCreated"].as_str().cmp(&b["timeCreated"].as_str()));
                Ok(page(
                    input,
                    items.iter().map(summary).collect(),
                    json!({
                        "maxAutoReclaimableTables": 3,
                        "autoReclaimableTables": 0,
                        "onDemandCapacityTables": 0,
                        "maxOnDemandCapacityTables": 3,
                    }),
                ))
            }
            "GetTable" => Ok(OpOutput::json(render(&self.table(ctx, input, name_or_id)?))),
            "UpdateTable" => {
                let t = self.table(ctx, input, name_or_id)?;
                let id = t["id"].as_str().unwrap_or_default().to_string();
                let mut schema = schema_of(&t)?;
                let mut patch = Map::new();
                if let Some(stmt) = b["ddlStatement"].as_str() {
                    let Ddl::Alter {
                        name,
                        add,
                        drop,
                        ttl_hours,
                    } = ddl::parse(stmt).map_err(invalid)?
                    else {
                        return Err(invalid("UpdateTable needs an ALTER TABLE statement"));
                    };
                    if !name.eq_ignore_ascii_case(t["name"].as_str().unwrap_or_default()) {
                        return Err(invalid(format!(
                            "The statement alters {name}, not this table"
                        )));
                    }
                    for d in drop {
                        if schema.primary.iter().any(|k| k.eq_ignore_ascii_case(&d)) {
                            return Err(invalid(format!("Cannot drop primary key column {d}")));
                        }
                        let n = schema.columns.len();
                        schema.columns.retain(|c| !c.name.eq_ignore_ascii_case(&d));
                        if schema.columns.len() == n {
                            return Err(invalid(format!("{d} is not a column of the table")));
                        }
                    }
                    for c in add {
                        if schema.column(&c.name).is_some() {
                            return Err(invalid(format!("Column {} already exists", c.name)));
                        }
                        schema.columns.push(c);
                    }
                    if ttl_hours.is_some() {
                        schema.ttl_hours = ttl_hours;
                    }
                    patch.insert("schema".into(), schema.to_json());
                    patch.insert("ddlStatement".into(), json!(stmt));
                }
                for k in ["tableLimits", "freeformTags", "definedTags"] {
                    if let Some(v) = b.get(k) {
                        patch.insert(k.into(), v.clone());
                    }
                }
                patch.insert("timeUpdated".into(), json!(self.ocids.now()));
                let t = self.ocids.update(ctx, &TABLE, &id, &Value::Object(patch))?;
                let wr = self.ocids.work_request(ctx, &TABLE, "UPDATED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "DeleteTable" => {
                let t = self.table(ctx, input, name_or_id)?;
                let id = t["id"].as_str().unwrap_or_default();
                self.ocids.delete(ctx, &TABLE, id)?;
                self.kv.drop_container(&ctx.sandbox, &rows_of(&t));
                let wr = self.ocids.work_request(ctx, &TABLE, "DELETED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ChangeTableCompartment" => {
                let t = self.table(ctx, input, name_or_id)?;
                let to = b["toCompartmentId"]
                    .as_str()
                    .ok_or_else(|| invalid("toCompartmentId is required"))?;
                let id = t["id"].as_str().unwrap_or_default();
                self.ocids.change_compartment(ctx, &TABLE, id, to)?;
                let t = self.ocids.get(ctx, &TABLE, id)?;
                let wr = self.ocids.work_request(ctx, &TABLE, "UPDATED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ListTableUsage" => {
                self.table(ctx, input, name_or_id)?;
                Ok(OpOutput::json(json!({"items": []})))
            }
            "CreateIndex" => {
                let t = self.table(ctx, input, name_or_id)?;
                let schema = schema_of(&t)?;
                let name = b["name"]
                    .as_str()
                    .ok_or_else(|| invalid("name is required"))?
                    .to_string();
                let keys = b["keys"]
                    .as_array()
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| invalid("keys are required"))?;
                for k in keys {
                    let col = k["columnName"].as_str().unwrap_or_default();
                    if schema.column(col).is_none() {
                        return Err(invalid(format!("{col} is not a column of the table")));
                    }
                }
                let exists = t["indexes"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|i| i["name"] == name.as_str()));
                if exists && b["isIfNotExists"] != true {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("Index {name} already exists"),
                    )
                    .with_code("IndexAlreadyExists"));
                }
                let id = t["id"].as_str().unwrap_or_default().to_string();
                if !exists {
                    let entry = json!({"name": name, "keys": keys});
                    self.ocids.modify(ctx, &TABLE, &id, |t| {
                        if let Some(a) = t["indexes"].as_array_mut() {
                            a.push(entry);
                        } else {
                            t["indexes"] = json!([entry]);
                        }
                        Ok(())
                    })?;
                }
                let wr = self.ocids.work_request(ctx, &TABLE, "UPDATED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ListIndexes" => {
                let t = self.table(ctx, input, name_or_id)?;
                let mut items: Vec<Value> = t["indexes"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| index_json(&t, i))
                    .collect();
                if let Some(n) = input.query("name") {
                    items.retain(|i| i["name"] == n);
                }
                Ok(page(input, items, json!({})))
            }
            "GetIndex" | "DeleteIndex" => {
                let t = self.table(ctx, input, name_or_id)?;
                let name = input.param("indexName").unwrap_or_default().to_string();
                let i = t["indexes"]
                    .as_array()
                    .and_then(|a| a.iter().find(|i| i["name"] == name.as_str()))
                    .cloned()
                    .ok_or_else(|| ocid::not_found("Index", &name))?;
                if op == "GetIndex" {
                    return Ok(OpOutput::json(index_json(&t, &i)));
                }
                let id = t["id"].as_str().unwrap_or_default().to_string();
                self.ocids.modify(ctx, &TABLE, &id, |t| {
                    if let Some(a) = t["indexes"].as_array_mut() {
                        a.retain(|i| i["name"] != name.as_str());
                    }
                    Ok(())
                })?;
                let wr = self.ocids.work_request(ctx, &TABLE, "UPDATED", &t)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "UpdateRow" => {
                let t = self.table(ctx, input, name_or_id)?;
                let schema = schema_of(&t)?;
                let mut row = schema
                    .row(&b["value"], b["isExactMatch"] == true)
                    .map_err(invalid)?;
                let generated = self.generate(ctx, &t, &schema, &mut row);
                let if_version = input.header("if-match").map(str::to_string);
                let option = b["option"].as_str().unwrap_or_default();
                let (version, old) = self.put_row(
                    ctx,
                    &t,
                    &schema,
                    row,
                    option,
                    if_version,
                    Self::ttl_hours(&schema, b),
                )?;
                let mut out = json!({"version": version, "usage": usage()});
                if let Some(g) = generated {
                    out["generatedValue"] = g;
                }
                if version.is_none() && b["isGetReturnRow"] == true {
                    if let Some(o) = &old {
                        out["existingVersion"] = version_of(o);
                        out["existingValue"] = self.row_json(&schema, o);
                    }
                }
                Ok(OpOutput::json(out))
            }
            "GetRow" => {
                let t = self.table(ctx, input, name_or_id)?;
                let schema = schema_of(&t)?;
                let key = self.key_from_query(&schema, input)?;
                let (shard, pk) = schema.key_of(&key).map_err(invalid)?;
                let r = self
                    .kv
                    .get(
                        &ctx.sandbox,
                        &rows_of(&t),
                        &Key::S(shard.to_string()),
                        Some(&Key::S(pk.to_string())),
                    )
                    .filter(|r| self.live(r));
                Ok(OpOutput::json(match r {
                    Some(r) => {
                        json!({"value": self.row_json(&schema, &r), "timeOfExpiration": Self::expiry(&r), "usage": usage()})
                    }
                    None => json!({"value": null, "timeOfExpiration": null, "usage": usage()}),
                }))
            }
            "DeleteRow" => {
                let t = self.table(ctx, input, name_or_id)?;
                let schema = schema_of(&t)?;
                let key = self.key_from_query(&schema, input)?;
                let if_version = input.header("if-match").map(str::to_string);
                let (ok, old) = self.delete_row(ctx, &t, &schema, &key, if_version)?;
                let mut out = json!({"isSuccess": ok, "usage": usage()});
                if input.query("isGetReturnRow") == Some("true") && !ok {
                    if let Some(o) = &old {
                        out["existingVersion"] = version_of(o);
                        out["existingValue"] = self.row_json(&schema, o);
                    }
                }
                Ok(OpOutput::json(out))
            }
            "PrepareStatement" => {
                let stmt = input
                    .query("statement")
                    .ok_or_else(|| invalid("statement is required"))?;
                sql::parse(stmt).map_err(invalid)?;
                Ok(OpOutput::json(
                    json!({"statement": B64.encode(stmt), "usage": usage()}),
                ))
            }
            "SummarizeStatement" => {
                let stmt = input
                    .query("statement")
                    .ok_or_else(|| invalid("statement is required"))?;
                Ok(OpOutput::json(summarize(stmt)))
            }
            "Query" => self.query(ctx, input),
            "ListWorkRequests" => Ok(OpOutput::json(json!({"items": []}))),
            "DeleteWorkRequest" => self
                .ocids
                .serve_work_requests(ctx, "GetWorkRequest", input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("nosql", op)))
                .map(|_| OpOutput::empty(204)),
            "ListWorkRequestErrors" | "ListWorkRequestLogs" => self
                .ocids
                .serve_work_requests(ctx, "GetWorkRequest", input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("nosql", op)))
                .map(|_| OpOutput::json(json!({"items": []}))),
            _ => self
                .ocids
                .serve_work_requests(ctx, op, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("nosql", op))),
        }
    }

    fn query(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let raw = b["statement"]
            .as_str()
            .ok_or_else(|| invalid("statement is required"))?;
        let text = if b["isPrepared"] == true {
            B64.decode(raw)
                .ok()
                .and_then(|v| String::from_utf8(v).ok())
                .ok_or_else(|| invalid("The prepared statement is not valid"))?
        } else {
            raw.to_string()
        };
        let stmt = sql::parse(&text).map_err(invalid)?;
        let mut lookup = input.clone();
        lookup.query.retain(|(k, _)| k != "compartmentId");
        if let Some(c) = b["compartmentId"].as_str() {
            lookup.query.push(("compartmentId".into(), c.into()));
        }
        let t = self.table(ctx, &lookup, stmt.table())?;
        let schema = schema_of(&t)?;
        let vars = b["variables"].as_object().cloned().unwrap_or_default();
        let table_name = t["name"].as_str().unwrap_or_default().to_string();
        let items = match &stmt {
            Stmt::Select { .. } => self.select(ctx, &t, &schema, &stmt, &vars, &table_name)?,
            Stmt::Insert {
                upsert,
                columns,
                values,
                returning,
                ..
            } => {
                let env_row = json!({});
                let env = Env {
                    row: &env_row,
                    alias: None,
                    table: &table_name,
                    vars: &vars,
                    group: None,
                };
                let cols: Vec<String> = match columns {
                    Some(c) => c.clone(),
                    None => schema.columns.iter().map(|c| c.name.clone()).collect(),
                };
                if cols.len() != values.len() {
                    return Err(invalid(
                        "The number of values does not match the number of columns",
                    ));
                }
                let mut v = Map::new();
                for (c, e) in cols.iter().zip(values) {
                    v.insert(
                        c.clone(),
                        env.eval(e).map_err(invalid)?.unwrap_or(Value::Null),
                    );
                }
                let mut row = schema.row(&Value::Object(v), true).map_err(invalid)?;
                self.generate(ctx, &t, &schema, &mut row);
                let option = if *upsert { "" } else { "IF_ABSENT" };
                let (version, _) = self.put_row(
                    ctx,
                    &t,
                    &schema,
                    row.clone(),
                    option,
                    None,
                    schema.ttl_hours,
                )?;
                match (returning, version.is_some()) {
                    (true, true) => vec![Value::Object(row)],
                    (true, false) => Vec::new(),
                    _ => vec![json!({"NumRowsInserted": i32::from(version.is_some())})],
                }
            }
            Stmt::Update {
                alias,
                sets,
                filter,
                returning,
                ..
            } => {
                let mut changed = Vec::new();
                for r in self.rows(ctx, &t) {
                    let cur = Value::Object(view(&schema, &r.doc));
                    let env = Env {
                        row: &cur,
                        alias: alias.as_deref(),
                        table: &table_name,
                        vars: &vars,
                        group: None,
                    };
                    if let Some(f) = filter {
                        if !env.test(f).map_err(invalid)? {
                            continue;
                        }
                    }
                    let mut next = cur.clone();
                    for (path, e) in sets {
                        let v = env.eval(e).map_err(invalid)?.unwrap_or(Value::Null);
                        if schema
                            .primary
                            .iter()
                            .any(|k| path.len() == 1 && k.eq_ignore_ascii_case(&path[0]))
                        {
                            return Err(invalid(format!(
                                "Cannot update primary key column {}",
                                path[0]
                            )));
                        }
                        set_path(&mut next, path, v);
                    }
                    let row = schema.row(&next, false).map_err(invalid)?;
                    let ttl = r
                        .expires
                        .map(|e| ((e - self.now_secs()).max(0) as u64).div_ceil(3600));
                    self.put_row(ctx, &t, &schema, row.clone(), "IF_PRESENT", None, ttl)?;
                    changed.push(Value::Object(row));
                }
                if *returning {
                    changed
                } else {
                    vec![json!({"NumRowsUpdated": changed.len()})]
                }
            }
            Stmt::Delete {
                alias,
                filter,
                returning,
                ..
            } => {
                let mut gone = Vec::new();
                for r in self.rows(ctx, &t) {
                    let cur = Value::Object(view(&schema, &r.doc));
                    let env = Env {
                        row: &cur,
                        alias: alias.as_deref(),
                        table: &table_name,
                        vars: &vars,
                        group: None,
                    };
                    if let Some(f) = filter {
                        if !env.test(f).map_err(invalid)? {
                            continue;
                        }
                    }
                    let key = cur.as_object().cloned().unwrap_or_default();
                    if self.delete_row(ctx, &t, &schema, &key, None)?.0 {
                        gone.push(cur);
                    }
                }
                if *returning {
                    gone
                } else {
                    vec![json!({"numRowsDeleted": gone.len()})]
                }
            }
        };
        let mut out = page(input, items, json!({}));
        if let mcle_sdk::Body::Json(v) = &mut out.body {
            v["usage"] = usage();
        }
        Ok(out)
    }

    fn select(
        &self,
        ctx: &RequestContext,
        t: &Value,
        schema: &Schema,
        stmt: &Stmt,
        vars: &Map<String, Value>,
        table: &str,
    ) -> Result<Vec<Value>, CloudError> {
        let Stmt::Select {
            items,
            distinct,
            alias,
            filter,
            group,
            order,
            limit,
            offset,
            ..
        } = stmt
        else {
            return Ok(Vec::new());
        };
        let alias = alias.as_deref();
        let mut rows: Vec<Value> = Vec::new();
        for r in self.rows(ctx, t) {
            let v = Value::Object(view(schema, &r.doc));
            if let Some(f) = filter {
                if !mk(alias, table, vars, &v).test(f).map_err(invalid)? {
                    continue;
                }
            }
            rows.push(v);
        }
        let aggregate = items
            .as_ref()
            .is_some_and(|i| i.iter().any(|(e, _)| sql::has_aggregate(e)));
        let eval_items = |env: &Env| -> Result<Value, CloudError> {
            match items {
                None => Ok(env.row.clone()),
                Some(items) => {
                    let mut o = Map::new();
                    for (e, name) in items {
                        let v = env.eval(e).map_err(invalid)?;
                        o.insert(name.clone(), v.unwrap_or(Value::Null));
                    }
                    Ok(Value::Object(o))
                }
            }
        };
        // Each output row keeps the source row its ORDER BY is evaluated against.
        let mut out: Vec<(Value, Value)> = Vec::new();
        if !group.is_empty() || aggregate {
            let mut groups: Vec<(Vec<Value>, Vec<Value>)> = Vec::new();
            for r in rows {
                let env = mk(alias, table, vars, &r);
                let k: Vec<Value> = group
                    .iter()
                    .map(|g| env.eval(g).map(|v| v.unwrap_or(Value::Null)))
                    .collect::<Result<_, _>>()
                    .map_err(invalid)?;
                match groups.iter_mut().find(|(gk, _)| *gk == k) {
                    Some((_, members)) => members.push(r),
                    None => groups.push((k, vec![r])),
                }
            }
            if groups.is_empty() && group.is_empty() {
                groups.push((Vec::new(), Vec::new()));
            }
            for (_, members) in &groups {
                let first = members.first().cloned().unwrap_or(json!({}));
                let env = Env {
                    row: &first,
                    alias,
                    table,
                    vars,
                    group: Some(members),
                };
                out.push((eval_items(&env)?, first.clone()));
            }
        } else {
            for r in rows {
                out.push((eval_items(&mk(alias, table, vars, &r))?, r));
            }
        }
        if !order.is_empty() {
            let keyed: Result<Vec<Keyed>, CloudError> = out
                .into_iter()
                .map(|(o, src)| {
                    let env = mk(alias, table, vars, &src);
                    let projected = mk(alias, table, vars, &o);
                    let k = order
                        .iter()
                        .map(|ob| {
                            let v = projected
                                .eval(&ob.expr)
                                .ok()
                                .flatten()
                                .filter(|_| matches!(ob.expr, Expr::Path(ref p) if p.len() == 1 && o.get(&p[0]).is_some()))
                                .map_or_else(|| env.eval(&ob.expr), |v| Ok(Some(v)));
                            v.map(|v| v.unwrap_or(Value::Null))
                        })
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(invalid)?;
                    Ok((k, (o, src)))
                })
                .collect();
            let mut keyed = keyed?;
            keyed.sort_by(|(a, _), (b, _)| {
                for (i, ob) in order.iter().enumerate() {
                    let (x, y) = (&a[i], &b[i]);
                    let o = match (x.is_null(), y.is_null()) {
                        (true, true) => Ordering::Equal,
                        (true, false) => {
                            if ob.nulls_first {
                                Ordering::Less
                            } else {
                                Ordering::Greater
                            }
                        }
                        (false, true) => {
                            if ob.nulls_first {
                                Ordering::Greater
                            } else {
                                Ordering::Less
                            }
                        }
                        _ => {
                            let o = sql::order(x, y);
                            if ob.desc {
                                o.reverse()
                            } else {
                                o
                            }
                        }
                    };
                    if o != Ordering::Equal {
                        return o;
                    }
                }
                Ordering::Equal
            });
            out = keyed.into_iter().map(|(_, v)| v).collect();
        }
        let mut result: Vec<Value> = out.into_iter().map(|(o, _)| o).collect();
        if *distinct {
            let mut seen: Vec<Value> = Vec::new();
            result.retain(|r| {
                let dup = seen.contains(r);
                if !dup {
                    seen.push(r.clone());
                }
                !dup
            });
        }
        let empty = json!({});
        let env = mk(alias, table, vars, &empty);
        let int = |e: &Option<Expr>| -> Result<Option<usize>, CloudError> {
            match e {
                None => Ok(None),
                Some(e) => env
                    .eval(e)
                    .map_err(invalid)?
                    .and_then(|v| v.as_u64())
                    .map(|n| Some(n as usize))
                    .ok_or_else(|| invalid("LIMIT and OFFSET must be non-negative integers")),
            }
        };
        let skip = int(offset)?.unwrap_or(0);
        let take = int(limit)?.unwrap_or(usize::MAX);
        Ok(result.into_iter().skip(skip).take(take).collect())
    }
}

/// Sort keys, then the output row and the source row they came from.
type Keyed = (Vec<Value>, (Value, Value));

fn mk<'a>(
    alias: Option<&'a str>,
    table: &'a str,
    vars: &'a Map<String, Value>,
    row: &'a Value,
) -> Env<'a> {
    Env {
        row,
        alias,
        table,
        vars,
        group: None,
    }
}

/// Whether JSON column values nest past what can safely be serialised. The walk is iterative.
fn too_deep<'a>(values: impl Iterator<Item = &'a Value>) -> bool {
    const MAX: usize = 64;
    let mut open: Vec<(&Value, usize)> = values.map(|v| (v, 1)).collect();
    while let Some((v, depth)) = open.pop() {
        if depth > MAX {
            return true;
        }
        match v {
            Value::Array(a) => open.extend(a.iter().map(|v| (v, depth + 1))),
            Value::Object(o) => open.extend(o.values().map(|v| (v, depth + 1))),
            _ => {}
        }
    }
    false
}

fn set_path(v: &mut Value, path: &[String], new: Value) {
    let Some((first, rest)) = path.split_first() else {
        return;
    };
    let Some(o) = v.as_object_mut() else { return };
    let key = o
        .keys()
        .find(|k| k.eq_ignore_ascii_case(first))
        .cloned()
        .unwrap_or_else(|| first.clone());
    if rest.is_empty() {
        o.insert(key, new);
    } else {
        let child = o.entry(key).or_insert_with(|| json!({}));
        if !child.is_object() {
            *child = json!({});
        }
        set_path(child, rest, new);
    }
}

/// Pages `items` with the `limit` and `page` query parameters and `opc-next-page`.
fn page(input: &OpInput, items: Vec<Value>, extra: Value) -> OpOutput {
    let start = input
        .query("page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = input
        .query("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .filter(|l| *l > 0)
        .unwrap_or(usize::MAX);
    let end = start.saturating_add(limit).min(items.len());
    let mut body = extra;
    body["items"] = json!(items.get(start.min(items.len())..end).unwrap_or_default());
    let out = OpOutput::json(body);
    if end < items.len() {
        out.with_header("opc-next-page", end.to_string())
    } else {
        out
    }
}

fn summarize(stmt: &str) -> Value {
    if let Ok(d) = ddl::parse(stmt) {
        return match d {
            Ddl::Create {
                name,
                if_not_exists,
                ..
            } => json!({
                "operation": "CREATE_TABLE", "tableName": name, "isIfNotExists": if_not_exists, "isIfExists": false,
            }),
            Ddl::Alter { name, .. } => {
                json!({"operation": "ALTER_TABLE", "tableName": name, "isIfNotExists": false, "isIfExists": false})
            }
        };
    }
    match sql::parse(stmt) {
        Ok(s) => {
            let op = match s {
                Stmt::Select { .. } => "SELECT",
                Stmt::Insert { upsert: true, .. } => "UPSERT",
                Stmt::Insert { .. } => "INSERT",
                Stmt::Update { .. } => "UPDATE",
                Stmt::Delete { .. } => "DELETE",
            };
            json!({"operation": op, "tableName": s.table(), "isIfNotExists": false, "isIfExists": false})
        }
        Err(e) => json!({"syntaxError": e}),
    }
}

#[async_trait::async_trait]
impl ServiceFacade for NoSql {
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
        self.handle(ctx, meta.name, &input)
    }
}
