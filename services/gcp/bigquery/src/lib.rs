#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod query;
mod routines;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const DATASET: &str = "bq_dataset";
const TABLE: &str = "bq_table";
const BASE: &str = "https://bigquery.googleapis.com/bigquery/v2";
/// Fields BigQuery computes; a client cannot set them.
const READ_ONLY: [&str; 9] = [
    "kind",
    "id",
    "etag",
    "selfLink",
    "creationTime",
    "lastModifiedTime",
    "datasetReference",
    "tableReference",
    "location",
];

/// What emulators hold, and which sandbox and project an external one serves.
#[derive(Default)]
struct Mirrors {
    held: HashMap<(SandboxId, String), query::Mirror>,
    claim: Option<(SandboxId, String)>,
}

/// BigQuery: datasets and tables are MCLE's own; queries and rows live in an emulator.
pub struct BigQuery {
    engine: CrudEngine,
    host: Host,
    mirrors: Mutex<Mirrors>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    let facade = Arc::new(BigQuery {
        engine: CrudEngine::new(host),
        host: host.clone(),
        mirrors: Mutex::default(),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&facade);
    mcle_engine_pubsub::relay::on(
        host,
        "bigquery",
        "gcp:bigquery:InsertLog",
        move |ctx, input| match handler.upgrade() {
            Some(bigquery) => bigquery.insert_log(ctx, input),
            None => Ok(()),
        },
    );
    facade
}

fn not_found(what: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, format!("Not found: {what}")).with_code("notFound")
}

fn invalid(msg: String) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("invalid")
}

fn valid_dataset_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 1024 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn valid_table_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= 1024
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' ' | '$'))
}

/// The columns of an exported log entry.
fn log_schema() -> Value {
    let column = |name: &str, ty: &str| json!({"name": name, "type": ty});
    json!({"fields": [
        column("logName", "STRING"),
        column("insertId", "STRING"),
        column("timestamp", "TIMESTAMP"),
        column("receiveTimestamp", "TIMESTAMP"),
        column("severity", "STRING"),
        column("textPayload", "STRING"),
    ]})
}

impl BigQuery {
    /// An entry a log sink exports: the table appears in the dataset at the first, and the row
    /// reaches it when a BigQuery emulator runs.
    fn insert_log(self: &Arc<Self>, ctx: &RequestContext, input: &Value) -> Result<(), CloudError> {
        let dataset = input["dataset"].as_str().unwrap_or_default();
        let table = input["table"].as_str().unwrap_or_default();
        let Some((project, ds)) = dataset
            .strip_prefix("projects/")
            .and_then(|d| d.split_once("/datasets/"))
        else {
            return Ok(());
        };
        let params = |extra: &[(&str, &str)]| {
            let mut all = vec![
                ("projectsId".to_string(), project.to_string()),
                ("datasetsId".to_string(), ds.to_string()),
            ];
            all.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
            all
        };
        let request = |path_params, body| OpInput {
            method: "POST".into(),
            path: String::new(),
            query: Vec::new(),
            path_params,
            headers: Vec::new(),
            body,
            raw: Default::default(),
        };
        let create = request(
            params(&[]),
            json!({"tableReference": {"tableId": table}, "schema": log_schema()}),
        );
        match self.handle(ctx, "tables.insert", &create) {
            Err(e) if e.kind != ErrorKind::Conflict => return Err(e),
            _ => {}
        }
        let entry = &input["entry"];
        let row: serde_json::Map<String, Value> = log_schema()["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["name"].as_str())
            .filter_map(|n| Some((n.to_string(), entry.get(n)?.clone())))
            .collect();
        let insert = request(
            params(&[("tablesId", table)]),
            json!({"rows": [{"insertId": entry["insertId"], "json": row}]}),
        );
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return Ok(());
        };
        let (bigquery, ctx) = (self.clone(), ctx.clone());
        runtime.spawn(async move {
            // Without an emulator there is nowhere to keep rows.
            let _ = bigquery
                .query_op(&ctx, "tabledata.insertAll", &insert)
                .await;
        });
        Ok(())
    }

    fn millis(&self) -> String {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000).to_string()
    }

    fn get(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        what: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, ty, id)
            .ok_or_else(|| not_found(what))
    }

    fn update(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: &Value,
        replace: bool,
    ) -> Result<Value, CloudError> {
        let mut out = rec.body.clone();
        if let (Some(dst), Some(src)) = (out.as_object_mut(), body.as_object()) {
            if replace {
                let keep: Vec<String> = dst
                    .keys()
                    .filter(|k| {
                        READ_ONLY.contains(&k.as_str())
                            || k.starts_with("num")
                            || *k == "type"
                            || *k == "access"
                    })
                    .cloned()
                    .collect();
                dst.retain(|k, _| keep.contains(k));
            }
            for (k, v) in src {
                if READ_ONLY.contains(&k.as_str()) {
                    continue;
                }
                if v.is_null() {
                    dst.remove(k);
                } else {
                    dst.insert(k.clone(), v.clone());
                }
            }
            dst.insert("lastModifiedTime".into(), json!(self.millis()));
            dst.insert("etag".into(), json!(self.host.ids.hex(16)));
        }
        Ok(self.engine.replace(&ctx.sandbox, rec, out)?.body)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        // One change at a time: a handler reads records, changes them and writes them back.
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sb = &ctx.sandbox;
        let project = input.param("projectsId").unwrap_or_default();
        let ds = input.param("datasetsId").unwrap_or_default();
        let ds_key = format!("{project}:{ds}");
        let ds_what = format!("Dataset {project}:{ds}");
        let now = self.millis();
        if op == "projects.getServiceAccount" {
            let number = mcle_cloud_gcp::project_number(project);
            return Ok(OpOutput::json(json!({
                "kind": "bigquery#getServiceAccountResponse",
                "email": format!("bq-{number}@bigquery-encryption.iam.gserviceaccount.com"),
            })));
        }
        if op.starts_with("tables.") && (op.ends_with("IamPolicy") || op.ends_with("Permissions")) {
            let tbl = input.param("tablesId").unwrap_or_default();
            let key = format!("{ds_key}.{tbl}");
            self.get(ctx, TABLE, &key, &format!("Table {key}"))?;
            let resource = iam::resource_name(input);
            return iam::serve_policy_op(&self.host, ctx, op, &resource, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("bigquery", op)));
        }
        Ok(OpOutput::json(match op {
            "datasets.insert" => {
                let id = input.body["datasetReference"]["datasetId"]
                    .as_str()
                    .unwrap_or_default();
                if !valid_dataset_id(id) {
                    return Err(invalid(format!("Invalid dataset ID \"{id}\". Dataset IDs must be alphanumeric (plus underscores) and must be at most 1024 characters long.")));
                }
                let key = format!("{project}:{id}");
                let mut body = input.body.clone();
                body["kind"] = json!("bigquery#dataset");
                body["id"] = json!(key);
                body["etag"] = json!(self.host.ids.hex(16));
                body["selfLink"] = json!(format!("{BASE}/projects/{project}/datasets/{id}"));
                body["datasetReference"] = json!({"datasetId": id, "projectId": project});
                body["creationTime"] = json!(now);
                body["lastModifiedTime"] = json!(now);
                body["type"] = json!("DEFAULT");
                if body["location"].is_null() {
                    body["location"] = json!("US");
                }
                if body["access"].is_null() {
                    body["access"] = json!([
                        {"role": "WRITER", "specialGroup": "projectWriters"},
                        {"role": "OWNER", "specialGroup": "projectOwners"},
                        {"role": "READER", "specialGroup": "projectReaders"},
                    ]);
                }
                let t = CrudTarget {
                    id: key.clone(),
                    name: id.to_string(),
                    parent: format!("{project}:"),
                };
                self.engine
                    .create(sb, DATASET, &t, body)?
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::Conflict,
                            format!("Already Exists: Dataset {key}"),
                        )
                        .with_code("duplicate")
                    })?
                    .body
            }
            "datasets.list" => {
                let items: Vec<Value> = self
                    .engine
                    .list(sb, DATASET, &format!("{project}:"))
                    .into_iter()
                    .map(|r| json!({"kind": "bigquery#dataset", "id": r.body["id"], "datasetReference": r.body["datasetReference"], "location": r.body["location"], "labels": r.body["labels"]}))
                    .collect();
                json!({"kind": "bigquery#datasetList", "datasets": items})
            }
            "datasets.get" => self.get(ctx, DATASET, &ds_key, &ds_what)?.body,
            "datasets.patch" | "datasets.update" => {
                let rec = self.get(ctx, DATASET, &ds_key, &ds_what)?;
                self.update(ctx, rec, &input.body, op.ends_with("update"))?
            }
            "datasets.delete" => {
                let rec = self.get(ctx, DATASET, &ds_key, &ds_what)?;
                let tables = self.engine.list(sb, TABLE, &format!("{ds_key}."));
                let routines = self
                    .engine
                    .list(sb, routines::ROUTINE, &format!("{ds_key}."));
                if !(tables.is_empty() && routines.is_empty())
                    && input.query("deleteContents") != Some("true")
                {
                    return Err(CloudError::new(
                        ErrorKind::InvalidArgument,
                        format!("Dataset {ds_key} is still in use"),
                    )
                    .with_code("resourceInUse"));
                }
                for t in tables {
                    self.engine.delete(sb, TABLE, &t.id);
                }
                for r in routines {
                    self.engine.delete(sb, routines::ROUTINE, &r.id);
                }
                self.engine.delete(sb, DATASET, &rec.id);
                return Ok(OpOutput::empty(204));
            }
            _ => {
                let dataset = self.get(ctx, DATASET, &ds_key, &ds_what)?;
                let tbl = input.param("tablesId").unwrap_or_default();
                let key = format!("{ds_key}.{tbl}");
                let what = format!("Table {key}");
                match op {
                    "tables.insert" => {
                        let id = input.body["tableReference"]["tableId"]
                            .as_str()
                            .unwrap_or_default();
                        if !valid_table_id(id) {
                            return Err(invalid(format!("Invalid table ID \"{id}\".")));
                        }
                        let key = format!("{ds_key}.{id}");
                        let mut body = input.body.clone();
                        body["kind"] = json!("bigquery#table");
                        body["id"] = json!(key);
                        body["etag"] = json!(self.host.ids.hex(16));
                        body["selfLink"] = json!(format!(
                            "{BASE}/projects/{project}/datasets/{ds}/tables/{id}"
                        ));
                        body["tableReference"] =
                            json!({"projectId": project, "datasetId": ds, "tableId": id});
                        body["creationTime"] = json!(now);
                        body["lastModifiedTime"] = json!(now);
                        body["location"] = dataset.body["location"].clone();
                        body["numBytes"] = json!("0");
                        body["numLongTermBytes"] = json!("0");
                        body["numRows"] = json!("0");
                        if body["type"].is_null() {
                            body["type"] = json!(if body["view"].is_object() {
                                "VIEW"
                            } else {
                                "TABLE"
                            });
                        }
                        let t = CrudTarget {
                            id: key.clone(),
                            name: id.to_string(),
                            parent: format!("{ds_key}."),
                        };
                        self.engine
                            .create(sb, TABLE, &t, body)?
                            .ok_or_else(|| {
                                CloudError::new(
                                    ErrorKind::Conflict,
                                    format!("Already Exists: Table {key}"),
                                )
                                .with_code("duplicate")
                            })?
                            .body
                    }
                    "tables.list" => {
                        let items: Vec<Value> = self
                            .engine
                            .list(sb, TABLE, &format!("{ds_key}."))
                            .into_iter()
                            .map(|r| json!({"kind": "bigquery#table", "id": r.body["id"], "tableReference": r.body["tableReference"], "type": r.body["type"], "creationTime": r.body["creationTime"]}))
                            .collect();
                        let n = items.len();
                        json!({"kind": "bigquery#tableList", "tables": items, "totalItems": n})
                    }
                    "tables.get" => self.get(ctx, TABLE, &key, &what)?.body,
                    "tables.patch" | "tables.update" => {
                        let rec = self.get(ctx, TABLE, &key, &what)?;
                        self.update(ctx, rec, &input.body, op.ends_with("update"))?
                    }
                    "tables.delete" => {
                        self.get(ctx, TABLE, &key, &what)?;
                        self.engine.delete(sb, TABLE, &key);
                        return Ok(OpOutput::empty(204));
                    }
                    _ if op.starts_with("routines.") => return self.routine_op(ctx, op, input),
                    _ => return Err(CloudError::not_implemented("bigquery", op)),
                }
            }
        }))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for BigQuery {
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
        self.sweep().await;
        if meta.name.starts_with("jobs.") || meta.name.starts_with("tabledata.") {
            return self.query_op(ctx, meta.name, &input).await;
        }
        let out = self.handle(ctx, meta.name, &input)?;
        if matches!(meta.name, "datasets.delete" | "tables.delete") {
            let project = input.param("projectsId").unwrap_or_default();
            let ds = input.param("datasetsId").unwrap_or_default();
            self.unmirror(ctx, project, ds, input.param("tablesId"))
                .await;
        }
        Ok(out)
    }
}
