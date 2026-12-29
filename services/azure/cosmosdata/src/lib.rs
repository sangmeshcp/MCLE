#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod patch;
mod sql;

use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_engine_kvdoc::{Change, Key, KvdocEngine, Record, Write, WriteError};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudRecord, CrudTarget, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::OffsetDateTime;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_DOC: usize = 2 * 1024 * 1024;
const DEFAULT_PAGE: usize = 100;

/// Cosmos DB for NoSQL on `<account>.documents.azure.com`. Databases and containers are the
/// `sql_database` and `sql_container` records the ARM control plane keeps, so either API sees
/// the other's; a container's items live in a kvdoc container keyed by the partition key
/// value and the item id.
pub struct CosmosData {
    crud: CrudEngine,
    kv: KvdocEngine,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CosmosData {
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

fn bad(message: impl Into<String>) -> Fail {
    fail(400, "BadRequest", message)
}

fn not_found() -> Fail {
    fail(
        404,
        "NotFound",
        "Entity with the specified id does not exist in the system.",
    )
}

fn conflict() -> Fail {
    fail(
        409,
        "Conflict",
        "Entity with the specified id already exists in the system.",
    )
}

fn precondition() -> Fail {
    fail(
        412,
        "PreconditionFailed",
        "Operation cannot be performed because one of the specified precondition is not met.",
    )
}

fn hash(parts: &[&str]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in parts {
        for b in p.bytes().chain([0u8]) {
            h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

fn rid(parts: &[&str], len: usize) -> String {
    let h = hash(parts).to_le_bytes();
    let bytes: Vec<u8> = (0..len).map(|i| h[i % 8] ^ (i as u8)).collect();
    B64.encode(bytes)
}

fn json_out(status: u16, v: &Value) -> OpOutput {
    let mut out = OpOutput::empty(status);
    out.body = Body::Text {
        content_type: "application/json".into(),
        data: v.to_string(),
    };
    out
}

fn error(f: &Fail) -> OpOutput {
    json_out(
        f.status,
        &json!({"code": f.code, "message": format!("Message: {{\"Errors\":[{}]}}", json!(f.message))}),
    )
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 255
        && !id.ends_with(' ')
        && !id.chars().any(|c| matches!(c, '/' | '\\' | '?' | '#'))
}

/// A container's settings, from its ARM record.
struct Coll {
    rec: CrudRecord,
    db_rid: String,
    rid: String,
    paths: Vec<String>,
    default_ttl: Option<i64>,
    items: String,
}

impl Coll {
    fn resource(&self) -> &Value {
        &self.rec.body["properties"]["resource"]
    }

    /// The partition key value of `doc` as a JSON array, `{}` standing for undefined.
    fn pk_of(&self, doc: &Value) -> String {
        let vals: Vec<Value> = self
            .paths
            .iter()
            .map(|p| {
                let mut v = Some(doc);
                for seg in p.trim_start_matches('/').split('/') {
                    v = v.and_then(|x| x.get(seg));
                }
                v.cloned().unwrap_or(json!({}))
            })
            .collect();
        Value::Array(vals).to_string()
    }
}

fn normalize_pk(header: &str) -> Result<String, Fail> {
    match serde_json::from_str::<Value>(header) {
        Ok(Value::Array(a)) => Ok(Value::Array(a).to_string()),
        Ok(v) => Ok(Value::Array(vec![v]).to_string()),
        Err(_) => Err(bad(format!(
            "Partition key provided either doesn't correspond to definition in the collection or doesn't match partition key field values specified in the document: {header}"
        ))),
    }
}

impl CosmosData {
    fn now(&self) -> OffsetDateTime {
        self.host.clock.now()
    }

    fn account(&self, sb: &SandboxId, name: &str) -> Option<CrudRecord> {
        let suffix = format!("/databaseaccounts/{name}");
        self.crud
            .list(sb, "account", "/")
            .into_iter()
            .find(|r| r.id.ends_with(&suffix))
    }

    fn db_id(acct: &CrudRecord, db: &str) -> String {
        format!("{}/sqldatabases/{}", acct.id, db.to_ascii_lowercase())
    }

    fn database(&self, sb: &SandboxId, acct: &CrudRecord, db: &str) -> Option<CrudRecord> {
        self.crud.get(sb, "sql_database", &Self::db_id(acct, db))
    }

    fn coll(&self, sb: &SandboxId, acct: &CrudRecord, db: &str, coll: &str) -> Result<Coll, Fail> {
        let dbr = self.database(sb, acct, db).ok_or_else(not_found)?;
        let id = format!("{}/containers/{}", dbr.id, coll.to_ascii_lowercase());
        let rec = self
            .crud
            .get(sb, "sql_container", &id)
            .ok_or_else(not_found)?;
        Ok(Self::coll_from(&dbr, rec))
    }

    fn coll_from(dbr: &CrudRecord, rec: CrudRecord) -> Coll {
        let r = &rec.body["properties"]["resource"];
        let paths = r["partitionKey"]["paths"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec!["/_partitionKey".to_string()]);
        let default_ttl = r["defaultTtl"].as_i64();
        let items = format!(
            "azure-cosmos/{}@{}",
            rec.id,
            rec.created.unix_timestamp_nanos()
        );
        Coll {
            db_rid: rid(&[&dbr.id], 4),
            rid: rid(&[&rec.id], 8),
            paths,
            default_ttl,
            items,
            rec,
        }
    }

    fn db_view(&self, rec: &CrudRecord) -> Value {
        let id = rec.body["properties"]["resource"]["id"]
            .as_str()
            .unwrap_or(&rec.name)
            .to_string();
        let r = rid(&[&rec.id], 4);
        json!({
            "id": id,
            "_rid": r,
            "_self": format!("dbs/{r}/"),
            "_etag": format!("\"{:016x}\"", hash(&[&rec.id, &rec.generation.to_string()])),
            "_colls": "colls/",
            "_users": "users/",
            "_ts": rec.updated.unix_timestamp(),
        })
    }

    fn coll_view(c: &Coll) -> Value {
        let mut v = c.resource().clone();
        if !v.is_object() {
            v = json!({});
        }
        v["id"] = json!(v["id"].as_str().unwrap_or(&c.rec.name));
        v["_rid"] = json!(c.rid);
        v["_self"] = json!(format!("dbs/{}/colls/{}/", c.db_rid, c.rid));
        v["_etag"] = json!(format!(
            "\"{:016x}\"",
            hash(&[&c.rec.id, &c.rec.generation.to_string()])
        ));
        v["_ts"] = json!(c.rec.updated.unix_timestamp());
        for (k, l) in [
            ("_docs", "docs/"),
            ("_sprocs", "sprocs/"),
            ("_triggers", "triggers/"),
            ("_udfs", "udfs/"),
            ("_conflicts", "conflicts/"),
        ] {
            v[k] = json!(l);
        }
        v
    }

    fn create_database(
        &self,
        sb: &SandboxId,
        acct: &CrudRecord,
        body: &Value,
    ) -> Result<CrudRecord, Fail> {
        let name = body["id"].as_str().unwrap_or_default();
        if !valid_id(name) {
            return Err(bad("The input name is invalid. Ensure to provide a unique non-empty string less than '255' characters."));
        }
        let display = format!(
            "{}/sqlDatabases/{name}",
            acct.body["id"].as_str().unwrap_or(&acct.id)
        );
        let id = Self::db_id(acct, name);
        let arm = json!({
            "id": display,
            "name": name,
            "type": "Microsoft.DocumentDB/databaseAccounts/sqlDatabases",
            "properties": {"resource": {"id": name}},
        });
        self.crud
            .create(
                sb,
                "sql_database",
                &CrudTarget {
                    id,
                    name: name.to_string(),
                    parent: format!("{}/", acct.id),
                },
                arm,
            )
            .map_err(|e| fail(500, "InternalServerError", e.message))?
            .ok_or_else(conflict)
    }

    fn create_coll(&self, sb: &SandboxId, dbr: &CrudRecord, body: &Value) -> Result<Coll, Fail> {
        let name = body["id"].as_str().unwrap_or_default();
        if !valid_id(name) {
            return Err(bad("The input name is invalid. Ensure to provide a unique non-empty string less than '255' characters."));
        }
        let mut res = body.clone();
        if res["partitionKey"].is_null() {
            res["partitionKey"] =
                json!({"paths": ["/_partitionKey"], "kind": "Hash", "systemKey": true});
        }
        if res["partitionKey"]["kind"].is_null() {
            res["partitionKey"]["kind"] = json!("Hash");
        }
        if res["indexingPolicy"].is_null() {
            res["indexingPolicy"] = json!({
                "indexingMode": "consistent",
                "automatic": true,
                "includedPaths": [{"path": "/*"}],
                "excludedPaths": [{"path": "/\"_etag\"/?"}],
            });
        }
        if res["conflictResolutionPolicy"].is_null() {
            res["conflictResolutionPolicy"] = json!({"mode": "LastWriterWins", "conflictResolutionPath": "/_ts", "conflictResolutionProcedure": ""});
        }
        if res["geospatialConfig"].is_null() {
            res["geospatialConfig"] = json!({"type": "Geography"});
        }
        let display = format!(
            "{}/containers/{name}",
            dbr.body["id"].as_str().unwrap_or(&dbr.id)
        );
        let id = format!("{}/containers/{}", dbr.id, name.to_ascii_lowercase());
        let arm = json!({
            "id": display,
            "name": name,
            "type": "Microsoft.DocumentDB/databaseAccounts/sqlDatabases/containers",
            "properties": {"resource": res},
        });
        let rec = self
            .crud
            .create(
                sb,
                "sql_container",
                &CrudTarget {
                    id,
                    name: name.to_string(),
                    parent: format!("{}/", dbr.id),
                },
                arm,
            )
            .map_err(|e| fail(500, "InternalServerError", e.message))?
            .ok_or_else(conflict)?;
        Ok(Self::coll_from(dbr, rec))
    }

    fn drop_coll(&self, sb: &SandboxId, dbr: &CrudRecord, rec: CrudRecord) {
        let c = Self::coll_from(dbr, rec);
        self.kv.drop_container(sb, &c.items);
        self.crud.delete(sb, "sql_container", &c.rec.id);
    }

    fn colls(&self, sb: &SandboxId, dbr: &CrudRecord) -> Vec<CrudRecord> {
        self.crud.list(sb, "sql_container", &format!("{}/", dbr.id))
    }

    fn base_url(ctx: &RequestContext, host: &str) -> String {
        let scheme = if ctx.public_base_url.starts_with("https") {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://{host}/")
    }

    /// Stores a document's system properties for a write that makes version `version`.
    fn stamp(&self, c: &Coll, mut doc: Map<String, Value>, version: u64) -> Map<String, Value> {
        let id = doc["id"].as_str().unwrap_or_default().to_string();
        let now = self.now();
        let r = rid(&[&c.rec.id, &id], 12);
        doc.insert("_rid".into(), json!(r));
        doc.insert(
            "_self".into(),
            json!(format!("dbs/{}/colls/{}/docs/{r}/", c.db_rid, c.rid)),
        );
        doc.insert(
            "_etag".into(),
            json!(format!(
                "\"{:016x}\"",
                hash(&[
                    &c.items,
                    &id,
                    &version.to_string(),
                    &now.unix_timestamp_nanos().to_string()
                ])
            )),
        );
        doc.insert("_attachments".into(), json!("attachments/"));
        doc.insert("_ts".into(), json!(now.unix_timestamp()));
        doc
    }

    fn expires(&self, c: &Coll, doc: &Map<String, Value>) -> Option<i64> {
        let ttl = c.default_ttl?;
        let ttl = doc.get("ttl").and_then(Value::as_i64).unwrap_or(ttl);
        (ttl > 0).then(|| self.now().unix_timestamp() + ttl)
    }

    fn user_doc(body: &Value) -> Result<Map<String, Value>, Fail> {
        let o = body
            .as_object()
            .ok_or_else(|| bad("The input content is invalid because the required properties - 'id; ' - are missing"))?;
        let id = o.get("id").and_then(Value::as_str).ok_or_else(|| {
            bad("The input content is invalid because the required properties - 'id; ' - are missing")
        })?;
        if !valid_id(id) {
            return Err(bad("The input name is invalid. Ensure to provide a unique non-empty string less than '255' characters."));
        }
        if serde_json::to_vec(body).map(|v| v.len()).unwrap_or(0) > MAX_DOC {
            return Err(fail(
                413,
                "RequestEntityTooLarge",
                "Request size is too large",
            ));
        }
        Ok(o.iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "_rid" | "_self" | "_etag" | "_attachments" | "_ts" | "_lsn"
                )
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect())
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<OpOutput, Fail> {
        let sb = &ctx.sandbox;
        let host = input.header("host").unwrap_or_default();
        let name = host
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let acct = self.account(sb, &name).ok_or_else(|| {
            fail(
                404,
                "NotFound",
                format!("Database account {name} was not found."),
            )
        })?;
        let body: Value = if input.raw.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&input.raw)
                .map_err(|e| bad(format!("The request payload is invalid: {e}")))?
        };
        let hdr = |n: &str| input.header(n);
        let truthy = |n: &str| hdr(n).is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let is_query = truthy("x-ms-documentdb-isquery")
            || hdr("content-type").is_some_and(|c| c.starts_with("application/query+json"));
        let db = input.param("db").unwrap_or_default();
        let coll = input.param("coll").unwrap_or_default();
        match op {
            "GetDatabaseAccount" => {
                let base = Self::base_url(ctx, host);
                let loc = acct.body["location"].as_str().unwrap_or("eastus");
                let region = json!([{"name": loc, "databaseAccountEndpoint": base}]);
                let level = acct.body["properties"]["consistencyPolicy"]["defaultConsistencyLevel"]
                    .as_str()
                    .unwrap_or("Session");
                Ok(json_out(
                    200,
                    &json!({
                        "_self": "",
                        "id": name,
                        "_rid": format!("{name}.documents.azure.com"),
                        "media": "//media/",
                        "addresses": "//addresses/",
                        "_dbs": "//dbs/",
                        "writableLocations": region,
                        "readableLocations": region,
                        "enableMultipleWriteLocations": false,
                        "continuousBackupEnabled": false,
                        "enableNRegionSynchronousCommit": false,
                        "userReplicationPolicy": {"asyncReplication": false, "minReplicaSetSize": 1, "maxReplicasetSize": 4},
                        "userConsistencyPolicy": {"defaultConsistencyLevel": level},
                        "systemReplicationPolicy": {"minReplicaSetSize": 1, "maxReplicasetSize": 4},
                        "readPolicy": {"primaryReadCoefficient": 1, "secondaryReadCoefficient": 1},
                        "queryEngineConfiguration": "{\"maxSqlQueryInputLength\":262144,\"maxJoinsPerSqlQuery\":5,\"maxLogicalAndPerSqlQuery\":500,\"maxLogicalOrPerSqlQuery\":500,\"maxUdfRefPerSqlQuery\":10,\"maxInExpressionItemsCount\":16000,\"queryMaxInMemorySortDocumentCount\":500,\"maxQueryRequestTimeoutFraction\":0.9,\"sqlAllowNonFiniteNumbers\":false,\"sqlAllowAggregateFunctions\":true,\"sqlAllowSubQuery\":true,\"sqlAllowScalarSubQuery\":true,\"allowNewKeywords\":true,\"sqlAllowLike\":true,\"sqlAllowGroupByClause\":true,\"maxSpatialQueryCells\":12,\"spatialMaxGeometryPointCount\":256,\"sqlDisableOptimizationFlags\":0,\"sqlAllowTop\":true,\"enableSpatialIndexing\":true}",
                    }),
                ))
            }
            "CreateDatabase" | "ListDatabases" if is_query || op == "ListDatabases" => {
                let mut dbs: Vec<CrudRecord> =
                    self.crud.list(sb, "sql_database", &format!("{}/", acct.id));
                dbs.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
                let views: Vec<Value> = dbs.iter().map(|r| self.db_view(r)).collect();
                let views = if is_query {
                    self.query_values(&body, views)?
                } else {
                    views
                };
                self.feed(input, "", "Databases", views)
            }
            "CreateDatabase" => {
                let rec = self.create_database(sb, &acct, &body)?;
                Ok(json_out(201, &self.db_view(&rec)))
            }
            "GetDatabase" => {
                let rec = self.database(sb, &acct, db).ok_or_else(not_found)?;
                Ok(json_out(200, &self.db_view(&rec)))
            }
            "DeleteDatabase" => {
                let rec = self.database(sb, &acct, db).ok_or_else(not_found)?;
                for c in self.colls(sb, &rec) {
                    self.drop_coll(sb, &rec, c);
                }
                self.crud.delete(sb, "sql_database", &rec.id);
                Ok(OpOutput::empty(204))
            }
            "CreateCollection" | "ListCollections" if is_query || op == "ListCollections" => {
                let dbr = self.database(sb, &acct, db).ok_or_else(not_found)?;
                let mut recs = self.colls(sb, &dbr);
                recs.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
                let views: Vec<Value> = recs
                    .into_iter()
                    .map(|r| Self::coll_view(&Self::coll_from(&dbr, r)))
                    .collect();
                let views = if is_query {
                    self.query_values(&body, views)?
                } else {
                    views
                };
                self.feed(input, &rid(&[&dbr.id], 4), "DocumentCollections", views)
            }
            "CreateCollection" => {
                let dbr = self.database(sb, &acct, db).ok_or_else(not_found)?;
                let c = self.create_coll(sb, &dbr, &body)?;
                self.kv.drop_container(sb, &c.items);
                Ok(json_out(201, &Self::coll_view(&c)))
            }
            "GetCollection" => {
                let c = self.coll(sb, &acct, db, coll)?;
                Ok(json_out(200, &Self::coll_view(&c)))
            }
            "ReplaceCollection" => {
                let c = self.coll(sb, &acct, db, coll)?;
                let old = c.resource().clone();
                if !body["partitionKey"].is_null()
                    && body["partitionKey"]["paths"] != old["partitionKey"]["paths"]
                {
                    return Err(bad(
                        "Partition key paths cannot be changed for a container.",
                    ));
                }
                let mut res = old;
                for k in [
                    "indexingPolicy",
                    "defaultTtl",
                    "uniqueKeyPolicy",
                    "conflictResolutionPolicy",
                    "analyticalStorageTtl",
                ] {
                    match body.get(k) {
                        Some(v) => res[k] = v.clone(),
                        None if k == "defaultTtl" => {
                            if let Some(o) = res.as_object_mut() {
                                o.remove(k);
                            }
                        }
                        None => {}
                    }
                }
                let mut arm = c.rec.body.clone();
                arm["properties"]["resource"] = res;
                let dbr = self.database(sb, &acct, db).ok_or_else(not_found)?;
                let rec = self
                    .crud
                    .replace(sb, c.rec, arm)
                    .map_err(|e| fail(500, "InternalServerError", e.message))?;
                Ok(json_out(200, &Self::coll_view(&Self::coll_from(&dbr, rec))))
            }
            "DeleteCollection" => {
                let c = self.coll(sb, &acct, db, coll)?;
                let dbr = self.database(sb, &acct, db).ok_or_else(not_found)?;
                self.drop_coll(sb, &dbr, c.rec);
                Ok(OpOutput::empty(204))
            }
            "ListPartitionKeyRanges" => {
                let c = self.coll(sb, &acct, db, coll)?;
                if hdr("a-im").is_some() && hdr("if-none-match").is_some() {
                    return Ok(OpOutput::empty(304).with_header("etag", "\"1\""));
                }
                let range = json!({
                    "_rid": format!("{}AgAAAAAAAAA=", &c.rid[..c.rid.len().min(8)]),
                    "id": "0",
                    "_etag": "\"00000000-0000-0000-0000-000000000000\"",
                    "minInclusive": "",
                    "maxExclusive": "FF",
                    "ridPrefix": 0,
                    "_self": format!("dbs/{}/colls/{}/pkranges/0/", c.db_rid, c.rid),
                    "throughputFraction": 1,
                    "status": "online",
                    "parents": [],
                    "_ts": c.rec.created.unix_timestamp(),
                    "_lsn": 1,
                });
                Ok(json_out(
                    200,
                    &json!({"_rid": c.rid, "PartitionKeyRanges": [range], "_count": 1}),
                )
                .with_header("etag", "\"1\"")
                .with_header("x-ms-item-count", "1"))
            }
            _ => self.items(ctx, op, input, &acct, &body, is_query),
        }
    }

    /// Runs a query body (`{"query": …, "parameters": […]}`) over `values`.
    fn query_values(&self, body: &Value, values: Vec<Value>) -> Result<Vec<Value>, Fail> {
        let text = body["query"].as_str().or(body.as_str()).unwrap_or_default();
        let q = sql::parse(text).map_err(bad)?;
        let params: Map<String, Value> = body["parameters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let n = p["name"].as_str()?.trim_start_matches('@').to_string();
                Some((n, p.get("value").cloned().unwrap_or(Value::Null)))
            })
            .collect();
        sql::run(&q, &values, &params).map_err(bad)
    }

    /// A page of a feed, with `x-ms-continuation` holding the next offset.
    fn feed(
        &self,
        input: &OpInput,
        rid: &str,
        key: &str,
        values: Vec<Value>,
    ) -> Result<OpOutput, Fail> {
        let max = input
            .header("x-ms-max-item-count")
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .map_or(usize::MAX, |n| n as usize)
            .min(if key == "Documents" { 1000 } else { usize::MAX });
        let max = if input.header("x-ms-max-item-count").is_none() && key == "Documents" {
            DEFAULT_PAGE
        } else {
            max
        };
        let start: usize = input
            .header("x-ms-continuation")
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        let total = values.len();
        let page: Vec<Value> = values.into_iter().skip(start).take(max).collect();
        let next = start + page.len();
        let mut out = json_out(200, &json!({"_rid": rid, key: page, "_count": page.len()}))
            .with_header("x-ms-item-count", page.len().to_string());
        if next < total {
            out = out.with_header("x-ms-continuation", next.to_string());
        }
        Ok(out)
    }

    fn items(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        acct: &CrudRecord,
        body: &Value,
        is_query: bool,
    ) -> Result<OpOutput, Fail> {
        let sb = &ctx.sandbox;
        let hdr = |n: &str| input.header(n);
        let truthy = |n: &str| hdr(n).is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let c = self.coll(
            sb,
            acct,
            input.param("db").unwrap_or_default(),
            input.param("coll").unwrap_or_default(),
        )?;
        self.kv.expire(sb, &c.items);
        let pk_header = hdr("x-ms-documentdb-partitionkey")
            .map(normalize_pk)
            .transpose()?;
        let lsn = |out: OpOutput| {
            let n = self.kv.stats(sb, &c.items).0;
            out.with_header("x-ms-session-token", format!("0:-1#{}", n + 1))
                .with_header("x-ms-request-charge", "1")
                .with_header(
                    "x-ms-alt-content-path",
                    format!(
                        "dbs/{}/colls/{}",
                        input.param("db").unwrap_or_default(),
                        c.rec.name
                    ),
                )
        };
        match op {
            "CreateDocument" if truthy("x-ms-cosmos-is-query-plan-request") => {
                let text = body["query"].as_str().unwrap_or_default();
                sql::parse(text).map_err(bad)?;
                Ok(json_out(
                    200,
                    &json!({
                        "partitionedQueryExecutionInfoVersion": 2,
                        "queryInfo": {
                            "distinctType": "None", "top": null, "offset": null, "limit": null,
                            "orderBy": [], "orderByExpressions": [], "groupByExpressions": [],
                            "groupByAliases": [], "aggregates": [], "groupByAliasToAggregateType": {},
                            "rewrittenQuery": "", "hasSelectValue": false, "dCountInfo": null,
                            "hasNonStreamingOrderBy": false,
                        },
                        "queryRanges": [{"min": "", "max": "FF", "isMinInclusive": true, "isMaxInclusive": false}],
                    }),
                ))
            }
            "CreateDocument" if is_query => {
                let docs: Vec<Value> = self
                    .kv
                    .all(sb, &c.items)
                    .into_iter()
                    .filter(|r| pk_header.as_ref().is_none_or(|p| r.pk == Key::S(p.clone())))
                    .map(|r| r.doc)
                    .collect();
                let values = self.query_values(body, docs)?;
                Ok(lsn(self.feed(input, &c.rid, "Documents", values)?))
            }
            "CreateDocument" if truthy("x-ms-cosmos-is-batch-request") => {
                Ok(lsn(self.batch(sb, &c, pk_header, body)?))
            }
            "CreateDocument" => {
                let doc = Self::user_doc(body)?;
                let pk = c.pk_of(&Value::Object(doc.clone()));
                if pk_header.as_ref().is_some_and(|h| *h != pk) {
                    return Err(bad("PartitionKey extracted from document doesn't match the one specified in the header."));
                }
                let upsert = truthy("x-ms-documentdb-is-upsert");
                let kind = if upsert { Kind::Upsert } else { Kind::Create };
                let w = self.plan(
                    &c,
                    kind,
                    pk,
                    doc["id"].as_str().unwrap_or_default().to_string(),
                    Some(doc),
                    hdr("if-match").map(str::to_string),
                );
                let out = self.kv.write(sb, vec![w]).map_err(write_error)?;
                let status = if out[0].old.is_some() { 200 } else { 201 };
                let r = out[0].new.clone().ok_or_else(not_found)?;
                Ok(lsn(self.doc_out(status, &r, input)))
            }
            "ListDocuments" => {
                let docs: Vec<Value> = self
                    .kv
                    .all(sb, &c.items)
                    .into_iter()
                    .filter(|r| pk_header.as_ref().is_none_or(|p| r.pk == Key::S(p.clone())))
                    .map(|r| r.doc)
                    .collect();
                Ok(lsn(self.feed(input, &c.rid, "Documents", docs)?))
            }
            _ => {
                let id = input.param("doc").unwrap_or_default().to_string();
                let pk = match pk_header {
                    Some(p) => p,
                    None if c.resource()["partitionKey"]["systemKey"] == true => "[{}]".to_string(),
                    None => {
                        return Err(bad(
                            "PartitionKey value must be supplied for this operation.",
                        ))
                    }
                };
                let if_match = hdr("if-match").map(str::to_string);
                match op {
                    "GetDocument" => {
                        let r = self
                            .kv
                            .get(sb, &c.items, &Key::S(pk), Some(&Key::S(id)))
                            .ok_or_else(not_found)?;
                        if hdr("if-none-match").is_some_and(|e| r.doc["_etag"] == e) {
                            return Ok(OpOutput::empty(304));
                        }
                        Ok(lsn(self.doc_out(200, &r, input)))
                    }
                    "DeleteDocument" => {
                        let w = self.plan(&c, Kind::Delete, pk, id, None, if_match);
                        self.kv.write(sb, vec![w]).map_err(write_error)?;
                        Ok(lsn(OpOutput::empty(204)))
                    }
                    "ReplaceDocument" => {
                        let doc = Self::user_doc(body)?;
                        if doc["id"].as_str() != Some(id.as_str()) {
                            return Err(bad("The id of the document in the body doesn't match the id in the request URI."));
                        }
                        if c.pk_of(&Value::Object(doc.clone())) != pk {
                            return Err(bad("PartitionKey extracted from document doesn't match the one specified in the header."));
                        }
                        let w = self.plan(&c, Kind::Replace, pk, id, Some(doc), if_match);
                        let out = self.kv.write(sb, vec![w]).map_err(write_error)?;
                        let r = out[0].new.clone().ok_or_else(not_found)?;
                        Ok(lsn(self.doc_out(200, &r, input)))
                    }
                    _ => {
                        let w = self.patch_plan(&c, pk, id, body.clone(), if_match);
                        let out = self.kv.write(sb, vec![w]).map_err(write_error)?;
                        let r = out[0].new.clone().ok_or_else(not_found)?;
                        Ok(lsn(self.doc_out(200, &r, input)))
                    }
                }
            }
        }
    }

    fn doc_out(&self, status: u16, r: &Record, input: &OpInput) -> OpOutput {
        let etag = r.doc["_etag"].as_str().unwrap_or_default().to_string();
        let minimal = input
            .header("prefer")
            .is_some_and(|p| p.contains("return=minimal"));
        if minimal {
            return OpOutput::empty(status).with_header("etag", etag);
        }
        json_out(status, &r.doc).with_header("etag", etag)
    }

    fn plan<'a>(
        &'a self,
        c: &'a Coll,
        kind: Kind,
        pk: String,
        id: String,
        doc: Option<Map<String, Value>>,
        if_match: Option<String>,
    ) -> Write<'a, Fail> {
        Write {
            container: c.items.clone(),
            pk: Key::S(pk),
            sk: Some(Key::S(id)),
            decide: Box::new(move |old: Option<&Record>| {
                if let (Some(m), Some(r)) = (&if_match, old) {
                    if m != "*" && r.doc["_etag"] != m.as_str() {
                        return Err(precondition());
                    }
                }
                match (kind, old) {
                    (Kind::Create, Some(_)) => return Err(conflict()),
                    (Kind::Replace | Kind::Delete | Kind::Read, None) => return Err(not_found()),
                    (Kind::Upsert, None) if if_match.is_some() => return Err(not_found()),
                    _ => {}
                }
                match kind {
                    Kind::Delete => Ok(Change::Delete),
                    Kind::Read => Ok(Change::Keep),
                    _ => {
                        let version = old.map_or(1, |r| r.version + 1);
                        let doc = self.stamp(c, doc.unwrap_or_default(), version);
                        let expires = self.expires(c, &doc);
                        Ok(Change::Put {
                            doc: Value::Object(doc),
                            index: BTreeMap::new(),
                            expires,
                        })
                    }
                }
            }),
        }
    }

    fn patch_plan<'a>(
        &'a self,
        c: &'a Coll,
        pk: String,
        id: String,
        body: Value,
        if_match: Option<String>,
    ) -> Write<'a, Fail> {
        let pk2 = pk.clone();
        Write {
            container: c.items.clone(),
            pk: Key::S(pk),
            sk: Some(Key::S(id)),
            decide: Box::new(move |old: Option<&Record>| {
                let r = old.ok_or_else(not_found)?;
                if let Some(m) = &if_match {
                    if m != "*" && r.doc["_etag"] != m.as_str() {
                        return Err(precondition());
                    }
                }
                if let Some(cond) = body["condition"].as_str() {
                    let q = sql::parse_condition(cond).map_err(bad)?;
                    if !sql::matches(&q, &r.doc, &Map::new()).map_err(bad)? {
                        return Err(precondition());
                    }
                }
                let ops = body["operations"]
                    .as_array()
                    .ok_or_else(|| bad("Patch request has no operations."))?;
                if ops.is_empty() || ops.len() > 10 {
                    return Err(bad("Patch request must have between 1 and 10 operations."));
                }
                let mut doc = r.doc.clone();
                for o in ops {
                    patch::apply(&mut doc, o).map_err(bad)?;
                    // `set` and `move` can stack values, past what a document may nest.
                    if patch::too_deep(&doc) {
                        return Err(bad("The document exceeds the maximum nesting depth."));
                    }
                }
                if doc["id"] != r.doc["id"] {
                    return Err(bad("The id of a document cannot be changed by a patch."));
                }
                if c.pk_of(&doc) != pk2 {
                    return Err(bad(
                        "The partition key of a document cannot be changed by a patch.",
                    ));
                }
                let doc = Self::user_doc(&doc)?;
                let doc = self.stamp(c, doc, r.version + 1);
                let expires = self.expires(c, &doc);
                Ok(Change::Put {
                    doc: Value::Object(doc),
                    index: BTreeMap::new(),
                    expires,
                })
            }),
        }
    }

    fn batch(
        &self,
        sb: &SandboxId,
        c: &Coll,
        pk: Option<String>,
        body: &Value,
    ) -> Result<OpOutput, Fail> {
        let ops = body
            .as_array()
            .ok_or_else(|| bad("The batch request is not valid."))?;
        if ops.is_empty() || ops.len() > 100 {
            return Err(bad("A batch must have between 1 and 100 operations."));
        }
        let pk =
            pk.ok_or_else(|| bad("PartitionKey value must be supplied for this operation."))?;
        let mut writes = Vec::new();
        let mut kinds = Vec::new();
        for o in ops {
            let kind = match o["operationType"].as_str().unwrap_or_default() {
                "Create" => Kind::Create,
                "Upsert" => Kind::Upsert,
                "Read" => Kind::Read,
                "Replace" => Kind::Replace,
                "Delete" => Kind::Delete,
                "Patch" => Kind::Patch,
                t => return Err(bad(format!("Unknown batch operation type {t}."))),
            };
            let if_match = o["ifMatch"].as_str().map(str::to_string);
            let w = match kind {
                Kind::Create | Kind::Upsert | Kind::Replace => {
                    let doc = Self::user_doc(&o["resourceBody"])?;
                    if c.pk_of(&Value::Object(doc.clone())) != pk {
                        return Err(bad("PartitionKey extracted from document doesn't match the one specified in the header."));
                    }
                    let id = doc["id"].as_str().unwrap_or_default().to_string();
                    self.plan(c, kind, pk.clone(), id, Some(doc), if_match)
                }
                Kind::Patch => self.patch_plan(
                    c,
                    pk.clone(),
                    o["id"].as_str().unwrap_or_default().to_string(),
                    o["resourceBody"].clone(),
                    if_match,
                ),
                _ => self.plan(
                    c,
                    kind,
                    pk.clone(),
                    o["id"].as_str().unwrap_or_default().to_string(),
                    None,
                    if_match,
                ),
            };
            kinds.push(kind);
            writes.push(w);
        }
        match self.kv.write_sequential(sb, writes) {
            Ok(done) => {
                let results: Vec<Value> = done
                    .iter()
                    .zip(&kinds)
                    .map(|(w, k)| {
                        let (status, rec) = match k {
                            Kind::Create => (201, w.new.as_ref()),
                            Kind::Upsert => {
                                (if w.old.is_some() { 200 } else { 201 }, w.new.as_ref())
                            }
                            Kind::Read => (200, w.old.as_ref()),
                            Kind::Delete => (204, None),
                            _ => (200, w.new.as_ref()),
                        };
                        let mut r = json!({"statusCode": status, "requestCharge": 1.0});
                        if let Some(rec) = rec {
                            r["eTag"] = rec.doc["_etag"].clone();
                            r["resourceBody"] = rec.doc.clone();
                        }
                        r
                    })
                    .collect();
                Ok(json_out(200, &Value::Array(results)))
            }
            Err(WriteError::Refused(i, f)) => {
                let results: Vec<Value> = (0..kinds.len())
                    .map(|j| {
                        if j == i {
                            json!({"statusCode": f.status, "requestCharge": 1.0, "subStatusCode": 0})
                        } else {
                            json!({"statusCode": 424, "requestCharge": 1.0, "subStatusCode": 5411})
                        }
                    })
                    .collect();
                Ok(json_out(207, &Value::Array(results)))
            }
            Err(e) => Err(write_error(e)),
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Create,
    Upsert,
    Read,
    Replace,
    Delete,
    Patch,
}

fn write_error(e: WriteError<Fail>) -> Fail {
    match e {
        WriteError::Refused(_, f) => f,
        WriteError::Duplicate(_) => bad("A batch cannot address the same item twice."),
        WriteError::Store(e) => fail(500, "InternalServerError", e.message),
    }
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for CosmosData {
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
            .with_header("x-ms-activity-id", ctx.request_id.clone())
            .with_header("x-ms-gatewayversion", "version=2.14.0"))
    }
}
