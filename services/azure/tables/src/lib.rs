#![forbid(unsafe_code)]

mod filter;
#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_azure::storage_props::{merge_properties, signed_identifiers};
use mcle_engine_crud::CrudEngine;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Record, Write, WriteError};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const VERSION: &str = "2019-02-02";
const MAX_PAGE: usize = 1000;
const MAX_ENTITY: usize = 1 << 20;

/// Table storage on `<account>.table.core.windows.net`, also served for Cosmos DB's Table
/// API on `<account>.table.cosmos.azure.com`. Table names live in the kvdoc container
/// `azure-tables/{account}`; a table's entities in `azure-table/{account}/{table}`, keyed by
/// `PartitionKey` and `RowKey`.
pub struct Tables {
    crud: CrudEngine,
    kv: KvdocEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Tables {
        crud: CrudEngine::new(host),
        kv: KvdocEngine::new(host),
        host: host.clone(),
    })
}

#[derive(Debug)]
struct Fail {
    status: u16,
    code: &'static str,
    message: String,
}

fn fail(status: u16, code: &'static str, message: impl Into<String>) -> Fail {
    Fail {
        status,
        code,
        message: message.into(),
    }
}

fn not_found() -> Fail {
    fail(
        404,
        "ResourceNotFound",
        "The specified resource does not exist.",
    )
}

fn table_not_found() -> Fail {
    fail(404, "TableNotFound", "The table specified does not exist.")
}

const PROPERTIES: &str = "azure-table-service-properties";
const ACL: &str = "azure-table-acl";
const DEFAULT_PROPERTIES: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?><StorageServiceProperties><Logging><Version>1.0</Version><Delete>false</Delete><Read>false</Read><Write>false</Write><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></Logging><HourMetrics><Version>1.0</Version><Enabled>false</Enabled><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></HourMetrics><MinuteMetrics><Version>1.0</Version><Enabled>false</Enabled><RetentionPolicy><Enabled>false</Enabled></RetentionPolicy></MinuteMetrics><Cors /></StorageServiceProperties>";

fn bad_xml() -> Fail {
    fail(
        400,
        "InvalidXmlDocument",
        "XML specified is not syntactically valid.",
    )
}

/// A complete XML document, declaration included.
fn document(data: &str) -> OpOutput {
    let mut out = OpOutput::empty(200);
    out.body = Body::Text {
        content_type: "application/xml".into(),
        data: data.into(),
    };
    out
}

fn bad(message: impl Into<String>) -> Fail {
    fail(400, "InvalidInput", message)
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Request Entity Too Large",
        _ => "Error",
    }
}

fn error_body(f: &Fail, prefix: &str) -> String {
    json!({"odata.error": {"code": f.code, "message": {"lang": "en-US", "value": format!("{prefix}{}", f.message)}}})
        .to_string()
}

fn error(f: &Fail) -> OpOutput {
    let mut out = OpOutput::empty(f.status).with_header("x-ms-error-code", f.code);
    out.body = Body::Text {
        content_type: "application/json;odata=minimalmetadata;streaming=true;charset=utf-8".into(),
        data: error_body(f, ""),
    };
    out
}

fn json_out(status: u16, v: &Value) -> OpOutput {
    let mut out = OpOutput::empty(status);
    out.body = Body::Text {
        content_type: "application/json;odata=minimalmetadata;streaming=true;charset=utf-8".into(),
        data: v.to_string(),
    };
    out
}

fn xml(data: &str) -> OpOutput {
    let mut out = OpOutput::empty(200);
    out.body = Body::Text {
        content_type: "application/xml".into(),
        data: format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>{data}"),
    };
    out
}

/// `2024-01-02T03:04:05.1234567Z`, the service's timestamp format.
fn timestamp(t: OffsetDateTime) -> String {
    let t = t.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:07}Z",
        t.year(),
        t.month() as u8,
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.nanosecond() / 100
    )
}

fn etag(ts: &str) -> String {
    format!("W/\"datetime'{}'\"", ts.replace(':', "%3A"))
}

fn record_etag(r: &Record) -> String {
    etag(r.doc["Timestamp"].as_str().unwrap_or_default())
}

fn valid_table_name(n: &str) -> bool {
    (3..=63).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_alphabetic())
        && n.chars().all(|c| c.is_ascii_alphanumeric())
        && !n.eq_ignore_ascii_case("tables")
}

fn valid_key(k: &str) -> bool {
    k.len() <= 1024
        && !k
            .chars()
            .any(|c| matches!(c, '/' | '\\' | '#' | '?') || c.is_control())
}

/// `table(PartitionKey='a',RowKey='b')` → `(table, Some((a, b)))`.
fn parse_entity_path(seg: &str) -> Option<(String, Option<(String, String)>)> {
    let Some(open) = seg.find('(') else {
        return Some((seg.to_string(), None));
    };
    let table = seg[..open].to_string();
    let inner = seg[open + 1..].strip_suffix(')')?;
    if inner.is_empty() {
        return Some((table, None));
    }
    let mut keys = BTreeMap::new();
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let eq = chars[i..].iter().position(|&c| c == '=')? + i;
        let name: String = chars[i..eq].iter().collect::<String>().trim().to_string();
        i = eq + 1;
        if chars.get(i) != Some(&'\'') {
            return None;
        }
        i += 1;
        let mut v = String::new();
        loop {
            match chars.get(i)? {
                '\'' if chars.get(i + 1) == Some(&'\'') => {
                    v.push('\'');
                    i += 2;
                }
                '\'' => {
                    i += 1;
                    break;
                }
                c => {
                    v.push(*c);
                    i += 1;
                }
            }
        }
        keys.insert(name, v);
        if chars.get(i) == Some(&',') {
            i += 1;
        }
    }
    Some((
        table,
        Some((keys.remove("PartitionKey")?, keys.remove("RowKey")?)),
    ))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Insert,
    Replace,
    Merge,
    Delete,
}

struct EntityOp {
    kind: Kind,
    pk: String,
    rk: String,
    if_match: Option<String>,
    body: Map<String, Value>,
}

fn entity_from_body(raw: &[u8]) -> Result<Map<String, Value>, Fail> {
    if raw.is_empty() {
        return Ok(Map::new());
    }
    if raw.len() > MAX_ENTITY {
        return Err(fail(
            413,
            "EntityTooLarge",
            "The entity is larger than the maximum allowed size (1MB).",
        ));
    }
    match serde_json::from_slice::<Value>(raw) {
        Ok(Value::Object(o)) => Ok(o),
        _ => Err(bad("The request body is not a valid JSON entity.")),
    }
}

fn user_props(body: &Map<String, Value>) -> Map<String, Value> {
    body.iter()
        .filter(|(k, _)| !k.starts_with("odata.") && k.as_str() != "Timestamp")
        .filter(|(k, _)| k.as_str() != "Timestamp@odata.type")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn check_entity(body: &Map<String, Value>) -> Result<(), Fail> {
    let props = body.keys().filter(|k| !k.contains('@')).count();
    if props > 254 {
        return Err(fail(
            400,
            "TooManyProperties",
            "The entity contains more properties than allowed.",
        ));
    }
    for (k, v) in body {
        if let Some(s) = v.as_str() {
            if s.len() > 64 * 1024 && !k.contains('@') {
                return Err(fail(
                    400,
                    "PropertyValueTooLarge",
                    "The property value exceeds the maximum allowed size (64KB).",
                ));
            }
        }
    }
    Ok(())
}

impl Tables {
    fn account_exists(&self, sb: &SandboxId, account: &str) -> bool {
        let storage = format!("/storageaccounts/{account}");
        let cosmos = format!("/databaseaccounts/{account}");
        self.crud
            .list(sb, "account", "/")
            .iter()
            .any(|r| r.id.ends_with(&storage) || r.id.ends_with(&cosmos))
    }

    fn registry(account: &str) -> String {
        mcle_cloud_azure::storage_keys::table_registry(account)
    }

    fn container(account: &str, table: &str) -> String {
        mcle_cloud_azure::storage_keys::table(account, table)
    }

    fn table(&self, sb: &SandboxId, account: &str, name: &str) -> Option<Record> {
        self.kv.get(
            sb,
            &Self::registry(account),
            &Key::S(name.to_ascii_lowercase()),
            None,
        )
    }

    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    /// A timestamp later than `old`'s, so every write changes the ETag.
    fn next_timestamp(&self, old: Option<&Record>) -> String {
        let mut t = self.now();
        if let Some(prev) = old
            .and_then(|r| r.doc["Timestamp"].as_str())
            .and_then(filter::parse_date)
        {
            if t <= prev {
                t = prev + time::Duration::nanoseconds(100);
            }
        }
        timestamp(t)
    }

    fn write<'a>(&'a self, container: &str, op: EntityOp) -> Write<'a, Fail> {
        let EntityOp {
            kind,
            pk,
            rk,
            if_match,
            body,
        } = op;
        Write {
            container: container.to_string(),
            pk: Key::S(pk.clone()),
            sk: Some(Key::S(rk.clone())),
            decide: Box::new(move |old: Option<&Record>| {
                match (kind, old, &if_match) {
                    (Kind::Insert, Some(_), _) => {
                        return Err(fail(
                            409,
                            "EntityAlreadyExists",
                            "The specified entity already exists.",
                        ))
                    }
                    (Kind::Delete, None, _) | (_, None, Some(_)) => return Err(not_found()),
                    (_, Some(r), Some(m)) if m != "*" && record_etag(r) != *m => {
                        return Err(fail(
                            412,
                            "UpdateConditionNotSatisfied",
                            "The update condition specified in the request was not satisfied.",
                        ))
                    }
                    _ => {}
                }
                if kind == Kind::Delete {
                    return Ok(Change::Delete);
                }
                let mut doc = match (kind, old) {
                    (Kind::Merge, Some(r)) => {
                        let mut d = r.doc.as_object().cloned().unwrap_or_default();
                        for k in body.keys().filter(|k| !k.contains('@')) {
                            d.remove(&format!("{k}@odata.type"));
                        }
                        d
                    }
                    _ => Map::new(),
                };
                for (k, v) in user_props(&body) {
                    doc.insert(k, v);
                }
                doc.insert("PartitionKey".into(), json!(pk));
                doc.insert("RowKey".into(), json!(rk));
                doc.insert("Timestamp".into(), json!(self.next_timestamp(old)));
                let size = serde_json::to_vec(&doc).map(|v| v.len()).unwrap_or(0);
                if size > MAX_ENTITY {
                    return Err(fail(
                        413,
                        "EntityTooLarge",
                        "The entity is larger than the maximum allowed size (1MB).",
                    ));
                }
                Ok(Change::Put {
                    doc: Value::Object(doc),
                    index: BTreeMap::new(),
                    expires: None,
                })
            }),
        }
    }

    fn render(&self, account: &str, table: &str, r: &Record, accept: &str) -> Value {
        let mut o = r.doc.as_object().cloned().unwrap_or_default();
        let none = accept.contains("nometadata");
        if none {
            o.retain(|k, _| !k.contains("@odata."));
        } else {
            o.insert(
                "odata.metadata".into(),
                json!(format!(
                    "https://{account}.table.core.windows.net/$metadata#{table}/@Element"
                )),
            );
            o.insert("Timestamp@odata.type".into(), json!("Edm.DateTime"));
        }
        o.insert("odata.etag".into(), json!(record_etag(r)));
        if none {
            o.remove("odata.etag");
        }
        Value::Object(o)
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<OpOutput, Fail> {
        let sb = &ctx.sandbox;
        let host = input.header("host").unwrap_or_default();
        let account = host
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let account = account
            .strip_suffix("-secondary")
            .map_or(account.clone(), str::to_string);
        if !self.account_exists(sb, &account) {
            return Err(not_found());
        }
        let accept = input.header("accept").unwrap_or("").to_ascii_lowercase();
        let no_content = input
            .header("prefer")
            .is_some_and(|p| p.contains("return-no-content"));
        match op {
            "Service_GetProperties" => {
                let stored = self
                    .host
                    .state
                    .get(PROPERTIES, sb, &account.to_ascii_lowercase());
                let body = stored.as_ref().and_then(Value::as_str);
                return Ok(document(body.unwrap_or(DEFAULT_PROPERTIES)));
            }
            "Service_SetProperties" => {
                let update = String::from_utf8_lossy(&input.raw);
                if !update.contains("<StorageServiceProperties") {
                    return Err(bad_xml());
                }
                let id = account.to_ascii_lowercase();
                let stored = self.host.state.get(PROPERTIES, sb, &id);
                let previous = stored.as_ref().and_then(Value::as_str);
                let merged = merge_properties(previous.unwrap_or(DEFAULT_PROPERTIES), &update);
                self.host.state.put(PROPERTIES, sb, &id, json!(merged));
                return Ok(OpOutput::empty(202));
            }
            "Service_GetStatistics" => {
                return Ok(xml("<StorageServiceStats><GeoReplication><Status>live</Status><LastSyncTime /></GeoReplication></StorageServiceStats>"));
            }
            "Table_Query" => return self.query_tables(sb, &account, input, &accept),
            "Table_Create" => {
                let body = entity_from_body(&input.raw)?;
                let name = body["TableName"].as_str().unwrap_or_default().to_string();
                if !valid_table_name(&name) {
                    return Err(fail(
                        400,
                        "InvalidResourceName",
                        "The specifed resource name contains invalid characters.",
                    ));
                }
                let doc = json!({"TableName": name});
                self.kv
                    .write(
                        sb,
                        vec![Write {
                            container: Self::registry(&account),
                            pk: Key::S(name.to_ascii_lowercase()),
                            sk: None,
                            decide: Box::new(|old: Option<&Record>| match old {
                                Some(_) => Err(fail(
                                    409,
                                    "TableAlreadyExists",
                                    "The table specified already exists.",
                                )),
                                None => Ok(Change::Put {
                                    doc: doc.clone(),
                                    index: BTreeMap::new(),
                                    expires: None,
                                }),
                            }),
                        }],
                    )
                    .map_err(Self::write_error)?;
                self.kv
                    .drop_container(sb, &Self::container(&account, &name));
                return Ok(if no_content {
                    OpOutput::empty(204).with_header("Preference-Applied", "return-no-content")
                } else {
                    json_out(
                        201,
                        &json!({
                            "odata.metadata": format!("https://{account}.table.core.windows.net/$metadata#Tables/@Element"),
                            "TableName": name,
                        }),
                    )
                });
            }
            "Table_Delete" => {
                let name = input.param("table").unwrap_or_default();
                if self.table(sb, &account, name).is_none() {
                    return Err(not_found());
                }
                self.kv
                    .write(
                        sb,
                        vec![Write::<Fail> {
                            container: Self::registry(&account),
                            pk: Key::S(name.to_ascii_lowercase()),
                            sk: None,
                            decide: Box::new(|_| Ok(Change::Delete)),
                        }],
                    )
                    .map_err(Self::write_error)?;
                let container = Self::container(&account, name);
                self.host.state.delete(ACL, sb, &container);
                self.kv.drop_container(sb, &container);
                return Ok(OpOutput::empty(204));
            }
            _ => {}
        }
        let (table, keys) = match op {
            "Table_QueryEntities"
            | "Table_InsertEntity"
            | "Table_GetAccessPolicy"
            | "Table_SetAccessPolicy" => {
                (input.param("table").unwrap_or_default().to_string(), None)
            }
            // `GET /Tables('name')`: asks whether one table exists.
            "Table_QueryEntityWithPartitionAndRowKey"
                if input
                    .param("entity")
                    .is_some_and(|e| e.starts_with("Tables('")) =>
            {
                let name = input.param("entity").unwrap_or_default();
                let name = name.trim_start_matches("Tables('").trim_end_matches("')");
                let Some(record) = self.table(sb, &account, name) else {
                    return Err(table_not_found());
                };
                return Ok(json_out(
                    200,
                    &json!({"TableName": record.doc["TableName"]}),
                ));
            }
            _ => parse_entity_path(input.param("entity").unwrap_or_default())
                .ok_or_else(|| bad("The entity key in the request URI is not valid."))?,
        };
        if op == "Table_InsertEntity" && table == "$batch" {
            return self.batch(sb, &account, input);
        }
        let Some(trec) = self.table(sb, &account, &table) else {
            return Err(table_not_found());
        };
        let table = trec.doc["TableName"].as_str().unwrap_or(&table).to_string();
        let container = Self::container(&account, &table);
        match (op, keys) {
            ("Table_GetAccessPolicy", _) => {
                let stored = self.host.state.get(ACL, sb, &container);
                let ids = stored.as_ref().and_then(Value::as_str).unwrap_or_default();
                Ok(xml(&format!(
                    "<SignedIdentifiers>{ids}</SignedIdentifiers>"
                )))
            }
            ("Table_SetAccessPolicy", _) => {
                let ids =
                    signed_identifiers(&String::from_utf8_lossy(&input.raw)).ok_or_else(bad_xml)?;
                self.host.state.put(ACL, sb, &container, json!(ids));
                Ok(OpOutput::empty(204))
            }
            ("Table_QueryEntities", _) | ("Table_QueryEntityWithPartitionAndRowKey", None) => {
                self.query_entities(sb, &account, &table, &container, input, &accept)
            }
            ("Table_QueryEntityWithPartitionAndRowKey", Some((pk, rk))) => {
                let r = self
                    .kv
                    .get(sb, &container, &Key::S(pk), Some(&Key::S(rk)))
                    .ok_or_else(not_found)?;
                let mut v = self.render(&account, &table, &r, &accept);
                if let Some(sel) = input.query("$select") {
                    v = select(v, sel);
                }
                Ok(json_out(200, &v).with_header("ETag", record_etag(&r)))
            }
            ("Table_InsertEntity", _) => {
                let body = entity_from_body(&input.raw)?;
                let op = Self::entity_op(Kind::Insert, None, body, None)?;
                let w = self.write(&container, op);
                let out = self.kv.write(sb, vec![w]).map_err(Self::write_error)?;
                let r = out[0].new.clone().ok_or_else(not_found)?;
                Ok(if no_content {
                    OpOutput::empty(204).with_header("Preference-Applied", "return-no-content")
                } else {
                    json_out(201, &self.render(&account, &table, &r, &accept))
                }
                .with_header("ETag", record_etag(&r)))
            }
            (o, Some((pk, rk))) => {
                let kind = match o {
                    "Table_UpdateEntity" => Kind::Replace,
                    "Table_MergeEntity" => Kind::Merge,
                    _ => Kind::Delete,
                };
                let body = if kind == Kind::Delete {
                    Map::new()
                } else {
                    entity_from_body(&input.raw)?
                };
                let if_match = input.header("if-match").map(str::to_string);
                let op = Self::entity_op(kind, Some((pk, rk)), body, if_match)?;
                let w = self.write(&container, op);
                let out = self.kv.write(sb, vec![w]).map_err(Self::write_error)?;
                let mut resp = OpOutput::empty(204);
                if let Some(r) = &out[0].new {
                    resp = resp.with_header("ETag", record_etag(r));
                }
                Ok(resp)
            }
            _ => Err(bad("The entity key in the request URI is not valid.")),
        }
    }

    fn entity_op(
        kind: Kind,
        keys: Option<(String, String)>,
        body: Map<String, Value>,
        if_match: Option<String>,
    ) -> Result<EntityOp, Fail> {
        check_entity(&body)?;
        let (pk, rk) = match keys {
            Some(k) => k,
            None => match (body["PartitionKey"].as_str(), body["RowKey"].as_str()) {
                (Some(p), Some(r)) => (p.to_string(), r.to_string()),
                _ => {
                    return Err(fail(
                        400,
                        "PropertiesNeedValue",
                        "The values are not specified for all properties in the entity.",
                    ))
                }
            },
        };
        for (name, k) in [("PartitionKey", &pk), ("RowKey", &rk)] {
            if !valid_key(k) {
                return Err(fail(
                    400,
                    "OutOfRangeInput",
                    format!("The '{name}' parameter of value '{k}' is out of range."),
                ));
            }
        }
        Ok(EntityOp {
            kind,
            pk,
            rk,
            if_match,
            body,
        })
    }

    fn write_error(e: WriteError<Fail>) -> Fail {
        match e {
            WriteError::Refused(_, f) => f,
            WriteError::Duplicate(_) => fail(
                400,
                "InvalidDuplicateRow",
                "The batch request contains multiple changes with same row key. An entity can appear only once in a batch request.",
            ),
            WriteError::Store(e) => fail(500, "InternalError", e.message),
        }
    }

    fn query_tables(
        &self,
        sb: &SandboxId,
        account: &str,
        input: &OpInput,
        accept: &str,
    ) -> Result<OpOutput, Fail> {
        let f = input
            .query("$filter")
            .map(filter::parse)
            .transpose()
            .map_err(|e| bad(format!("The query filter is not valid: {e}")))?;
        let top = top(input)?;
        let next = input.query("NextTableName").unwrap_or_default();
        let mut names: Vec<String> = self
            .kv
            .all(sb, &Self::registry(account))
            .into_iter()
            .filter_map(|r| r.doc["TableName"].as_str().map(str::to_string))
            .filter(|n| f.as_ref().is_none_or(|f| filter::eval(f, &table_entity(n))))
            .filter(|n| n.to_ascii_lowercase().as_str() >= next)
            .collect();
        let more = names.len() > top;
        let cont = more.then(|| names[top].to_ascii_lowercase());
        names.truncate(top);
        let value: Vec<Value> = names
            .iter()
            .map(|n| {
                if accept.contains("fullmetadata") {
                    json!({
                        "odata.type": format!("{account}.Tables"),
                        "odata.id": format!("https://{account}.table.core.windows.net/Tables('{n}')"),
                        "odata.editLink": format!("Tables('{n}')"),
                        "TableName": n,
                    })
                } else {
                    json!({"TableName": n})
                }
            })
            .collect();
        let mut body = json!({"value": value});
        if !accept.contains("nometadata") {
            body["odata.metadata"] = json!(format!(
                "https://{account}.table.core.windows.net/$metadata#Tables"
            ));
        }
        let mut out = json_out(200, &body);
        if let Some(c) = cont {
            out = out.with_header("x-ms-continuation-NextTableName", c);
        }
        Ok(out)
    }

    fn query_entities(
        &self,
        sb: &SandboxId,
        account: &str,
        table: &str,
        container: &str,
        input: &OpInput,
        accept: &str,
    ) -> Result<OpOutput, Fail> {
        let f = input
            .query("$filter")
            .map(filter::parse)
            .transpose()
            .map_err(|e| bad(format!("The query filter is not valid: {e}")))?;
        let top = top(input)?;
        let decode = |n: &str| {
            input
                .query(n)
                .and_then(|v| B64.decode(v).ok())
                .and_then(|v| String::from_utf8(v).ok())
        };
        let start =
            decode("NextPartitionKey").map(|p| (p, decode("NextRowKey").unwrap_or_default()));
        let mut rows = Vec::new();
        let mut cont = None;
        for r in self.kv.all(sb, container) {
            let (Key::S(pk), Some(Key::S(rk))) = (&r.pk, &r.sk) else {
                continue;
            };
            if let Some((sp, sr)) = &start {
                if (pk, rk) < (sp, sr) {
                    continue;
                }
            }
            let Some(doc) = r.doc.as_object() else {
                continue;
            };
            if !f.as_ref().is_none_or(|f| filter::eval(f, doc)) {
                continue;
            }
            if rows.len() == top {
                cont = Some((pk.clone(), rk.clone()));
                break;
            }
            let mut v = self.render(account, table, &r, accept);
            if let Value::Object(o) = &mut v {
                o.remove("odata.metadata");
            }
            if let Some(sel) = input.query("$select") {
                v = select(v, sel);
            }
            rows.push(v);
        }
        let mut body = json!({"value": rows});
        if !accept.contains("nometadata") {
            body["odata.metadata"] = json!(format!(
                "https://{account}.table.core.windows.net/$metadata#{table}"
            ));
        }
        let mut out = json_out(200, &body);
        if let Some((p, r)) = cont {
            out = out
                .with_header("x-ms-continuation-NextPartitionKey", B64.encode(p))
                .with_header("x-ms-continuation-NextRowKey", B64.encode(r));
        }
        Ok(out)
    }

    /// An entity group transaction: a `multipart/mixed` batch holding one changeset.
    fn batch(&self, sb: &SandboxId, account: &str, input: &OpInput) -> Result<OpOutput, Fail> {
        let ct = input.header("content-type").unwrap_or_default();
        let outer = boundary(ct).ok_or_else(|| bad("The batch request is not valid."))?;
        let raw = String::from_utf8_lossy(&input.raw).to_string();
        let mut requests = Vec::new();
        for part in parts(&raw, &outer) {
            let (headers, body) = split_head(part);
            match header_value(headers, "content-type").and_then(boundary) {
                Some(cs) => requests.extend(parts(body, &cs).into_iter().map(str::to_string)),
                None => requests.push(part.to_string()),
            }
        }
        if requests.len() > 100 {
            return Err(bad(
                "The batch request operation exceeds the maximum 100 changes per change set.",
            ));
        }
        let resp_boundary = format!("batchresponse_{}", ctx_id(&raw));
        let cs_boundary = format!("changesetresponse_{}", ctx_id(&raw));
        let mut plans = Vec::new();
        let mut content_ids = Vec::new();
        let mut table_name: Option<String> = None;
        let mut partition: Option<String> = None;
        for (i, req) in requests.iter().enumerate() {
            let (_, http) = split_head(req);
            let (head, body) = split_head(http);
            let mut lines = head.lines();
            let request_line = lines.next().unwrap_or_default();
            let mut it = request_line.split_whitespace();
            let method = it.next().unwrap_or_default().to_ascii_uppercase();
            let url = it.next().unwrap_or_default();
            content_ids.push(
                header_value(head, "content-id")
                    .unwrap_or_default()
                    .to_string(),
            );
            let path = url
                .split_once("://")
                .map_or(url, |(_, r)| r.find('/').map_or("", |i| &r[i..]));
            let path = path.split('?').next().unwrap_or_default();
            let seg = percent_decode(path.trim_start_matches('/'));
            let (table, keys) = parse_entity_path(&seg).ok_or_else(|| {
                bad(format!(
                    "{i}:The entity key in the request URI is not valid."
                ))
            })?;
            let kind = match (method.as_str(), &keys) {
                ("POST", None) => Kind::Insert,
                ("PUT", Some(_)) => Kind::Replace,
                ("PATCH" | "MERGE", Some(_)) => Kind::Merge,
                ("DELETE", Some(_)) => Kind::Delete,
                _ => {
                    return Err(bad(format!(
                        "{i}:The batch request operation is not supported."
                    )))
                }
            };
            let body = if kind == Kind::Delete {
                Map::new()
            } else {
                entity_from_body(body.trim().as_bytes())?
            };
            let ifm = header_value(head, "if-match").map(str::to_string);
            let op = Self::entity_op(kind, keys, body, ifm).map_err(|mut f| {
                f.message = format!("{i}:{}", f.message);
                f
            })?;
            if table_name
                .as_ref()
                .is_some_and(|t| !t.eq_ignore_ascii_case(&table))
                || partition.as_ref().is_some_and(|p| *p != op.pk)
            {
                return Ok(batch_failure(
                    &resp_boundary,
                    &cs_boundary,
                    &content_ids[i],
                    &fail(
                        400,
                        "CommandsInBatchActOnDifferentPartitions",
                        "All commands in a batch must operate on same entity group.",
                    ),
                    i,
                ));
            }
            table_name = Some(table);
            partition = Some(op.pk.clone());
            plans.push(op);
        }
        let Some(table) = table_name else {
            return Err(bad("The batch request body is empty."));
        };
        if self.table(sb, account, &table).is_none() {
            return Ok(batch_failure(
                &resp_boundary,
                &cs_boundary,
                content_ids.first().map_or("", String::as_str),
                &table_not_found(),
                0,
            ));
        }
        let container = Self::container(account, &table);
        let kinds: Vec<Kind> = plans.iter().map(|p| p.kind).collect();
        let writes = plans
            .into_iter()
            .map(|p| self.write(&container, p))
            .collect();
        let written = match self.kv.write(sb, writes) {
            Ok(w) => w,
            Err(WriteError::Refused(i, f)) => {
                return Ok(batch_failure(
                    &resp_boundary,
                    &cs_boundary,
                    &content_ids[i],
                    &f,
                    i,
                ))
            }
            Err(WriteError::Duplicate(i)) => {
                let f = Self::write_error(WriteError::Duplicate(i));
                return Ok(batch_failure(
                    &resp_boundary,
                    &cs_boundary,
                    &content_ids[i],
                    &f,
                    i,
                ));
            }
            Err(e) => return Err(Self::write_error(e)),
        };
        let mut body = format!(
            "--{resp_boundary}\r\nContent-Type: multipart/mixed; boundary={cs_boundary}\r\n\r\n"
        );
        for (i, w) in written.iter().enumerate() {
            body += &format!(
                "--{cs_boundary}\r\nContent-Type: application/http\r\nContent-Transfer-Encoding: binary\r\n\r\nHTTP/1.1 204 No Content\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-cache\r\nDataServiceVersion: 1.0;\r\n"
            );
            if !content_ids[i].is_empty() {
                body += &format!("Content-ID: {}\r\n", content_ids[i]);
            }
            if kinds[i] != Kind::Delete {
                if let Some(r) = &w.new {
                    body += &format!(
                        "Preference-Applied: return-no-content\r\nETag: {}\r\n",
                        record_etag(r)
                    );
                }
            }
            body += "\r\n";
        }
        body += &format!("--{cs_boundary}--\r\n--{resp_boundary}--\r\n");
        Ok(multipart(&resp_boundary, body))
    }
}

fn multipart(boundary: &str, body: String) -> OpOutput {
    let mut out = OpOutput::empty(202);
    out.body = Body::Text {
        content_type: format!("multipart/mixed; boundary={boundary}"),
        data: body,
    };
    out
}

fn batch_failure(rb: &str, cb: &str, content_id: &str, f: &Fail, index: usize) -> OpOutput {
    let mut body = format!(
        "--{rb}\r\nContent-Type: multipart/mixed; boundary={cb}\r\n\r\n--{cb}\r\nContent-Type: application/http\r\nContent-Transfer-Encoding: binary\r\n\r\nHTTP/1.1 {} {}\r\nX-Content-Type-Options: nosniff\r\nDataServiceVersion: 3.0;\r\n",
        f.status,
        reason(f.status)
    );
    if !content_id.is_empty() {
        body += &format!("Content-ID: {content_id}\r\n");
    }
    let prefix = if f.message.starts_with(|c: char| c.is_ascii_digit()) {
        String::new()
    } else {
        format!("{index}:")
    };
    body += &format!(
        "Content-Type: application/json;odata=minimalmetadata;streaming=true;charset=utf-8\r\n\r\n{}\r\n--{cb}--\r\n--{rb}--\r\n",
        error_body(f, &prefix)
    );
    multipart(rb, body)
}

fn ctx_id(raw: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in raw.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn boundary(content_type: &str) -> Option<String> {
    content_type
        .split(';')
        .map(str::trim)
        .find_map(|p| p.strip_prefix("boundary="))
        .map(|b| b.trim_matches('"').to_string())
}

fn parts<'a>(body: &'a str, boundary: &str) -> Vec<&'a str> {
    let delim = format!("--{boundary}");
    body.split(delim.as_str())
        .skip(1)
        .take_while(|p| !p.starts_with("--"))
        .map(|p| p.trim_start_matches(['\r', '\n']))
        .collect()
}

fn split_head(s: &str) -> (&str, &str) {
    if let Some(i) = s.find("\r\n\r\n") {
        (&s[..i], &s[i + 4..])
    } else if let Some(i) = s.find("\n\n") {
        (&s[..i], &s[i + 2..])
    } else {
        (s, "")
    }
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn top(input: &OpInput) -> Result<usize, Fail> {
    match input.query("$top") {
        None => Ok(MAX_PAGE),
        Some(t) => match t.parse::<usize>() {
            Ok(n) if (1..=MAX_PAGE).contains(&n) => Ok(n),
            _ => Err(bad("The requested $top value is out of range.")),
        },
    }
}

fn table_entity(name: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("TableName".into(), json!(name));
    m
}

fn select(v: Value, sel: &str) -> Value {
    let keep: Vec<&str> = sel.split(',').map(str::trim).collect();
    let Value::Object(o) = v else { return v };
    Value::Object(
        o.into_iter()
            .filter(|(k, _)| {
                k.starts_with("odata.") || keep.contains(&k.split('@').next().unwrap_or_default())
            })
            .collect(),
    )
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Tables {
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
        // Writes read records and write them back, so they take turns; reads do not.
        let _turn = (!matches!(input.method.as_str(), "GET" | "HEAD")).then(|| {
            TURN.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let out = self
            .handle(ctx, meta.name, &input)
            .unwrap_or_else(|f| error(&f));
        Ok(out
            .with_header("x-ms-version", VERSION)
            .with_header("DataServiceVersion", "3.0;"))
    }
}
