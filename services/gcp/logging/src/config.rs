//! Sinks, exclusions, log buckets, views and links under a project, folder, organization or
//! billing account. Records only, except that sinks and exclusions act on what is written.

use crate::Logging;
use mcle_cloud_gcp::{iam, project_number};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

pub(crate) const SINK: &str = "sink";
pub(crate) const EXCLUSION: &str = "exclusion";
const BUCKET: &str = "logBucket";
const VIEW: &str = "logView";
const LINK: &str = "logLink";
const OPERATION: &str = "logOperation";
const TYPES: &str = "type.googleapis.com/google.logging.v2";

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("INVALID_ARGUMENT")
}

fn precondition(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("FAILED_PRECONDITION")
}

fn not_found(what: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, format!("{what} does not exist")).with_code("NOT_FOUND")
}

fn exists(what: &str) -> CloudError {
    CloudError::new(ErrorKind::AlreadyExists, format!("{what} already exists"))
        .with_code("ALREADY_EXISTS")
}

/// Whether `op` is one of the configuration operations served here.
pub(crate) fn serves(op: &str) -> bool {
    ["sinks.", "exclusions.", "buckets.", "locations."]
        .iter()
        .any(|c| op.starts_with(c) || op.contains(&format!(".{c}")))
}

/// The resource the request is under, such as `projects/p/locations/global`.
fn parent_of(input: &OpInput) -> String {
    let mut parts = Vec::new();
    let mut lead = None;
    for (k, v) in &input.path_params {
        match k.as_str() {
            "v2Id" => lead = Some(v.clone()),
            "v2Id1" => parts.push(format!("{}/{v}", lead.take().unwrap_or_default())),
            "projectsId" | "foldersId" | "organizationsId" | "billingAccountsId"
            | "locationsId" => parts.push(format!("{}/{v}", k.trim_end_matches("Id"))),
            _ => {}
        }
    }
    parts.join("/")
}

/// Fields a caller may set on a sink.
const SINK_FIELDS: [&str; 7] = [
    "destination",
    "filter",
    "description",
    "disabled",
    "exclusions",
    "includeChildren",
    "bigqueryOptions",
];

fn check_filter(filter: &Value) -> Result<(), CloudError> {
    crate::filter::parse(filter.as_str().unwrap_or_default())
        .map(drop)
        .map_err(|e| invalid(format!("Invalid filter: {e}")))
}

fn check_sink(sink: &Value) -> Result<(), CloudError> {
    let destination = sink["destination"].as_str().unwrap_or_default().trim();
    if destination.is_empty() {
        return Err(invalid("Sink must have a destination"));
    }
    let known = [
        "storage.googleapis.com/",
        "pubsub.googleapis.com/projects/",
        "bigquery.googleapis.com/projects/",
        "logging.googleapis.com/projects/",
        "logging.googleapis.com/folders/",
        "logging.googleapis.com/organizations/",
    ];
    if !known.iter().any(|p| destination.starts_with(p)) {
        return Err(invalid(format!(
            "Unsupported sink destination: {destination}"
        )));
    }
    check_filter(&sink["filter"])?;
    for e in sink["exclusions"].as_array().into_iter().flatten() {
        check_filter(&e["filter"])?;
    }
    Ok(())
}

fn page(input: &OpInput, field: &str, items: Vec<Value>) -> Value {
    let size = input
        .query("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1000);
    let start = input
        .query("pageToken")
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = start.saturating_add(size).min(items.len());
    let mut out = serde_json::Map::new();
    out.insert(field.into(), json!(items[start..end]));
    if end < items.len() {
        out.insert("nextPageToken".into(), json!(end.to_string()));
    }
    Value::Object(out)
}

/// The masked fields of `patch` laid over `body`.
fn merge(body: &mut Value, patch: &Value, mask: &str, settable: &[&str]) -> Result<(), CloudError> {
    let camel = |f: &str| {
        let mut parts = f.trim().split('.').next().unwrap_or_default().split('_');
        let mut out = parts.next().unwrap_or_default().to_string();
        for p in parts {
            let mut c = p.chars();
            out.extend(c.next().into_iter().flat_map(char::to_uppercase));
            out.push_str(c.as_str());
        }
        out
    };
    let fields: Vec<String> = if mask.is_empty() {
        patch
            .as_object()
            .into_iter()
            .flat_map(|o| o.keys().cloned())
            .filter(|k| settable.contains(&k.as_str()))
            .collect()
    } else {
        mask.split(',').map(camel).collect()
    };
    for f in fields {
        if !settable.contains(&f.as_str()) {
            return Err(invalid(format!("Field {f} cannot be updated")));
        }
        match patch.get(&f) {
            Some(v) => body[&f] = v.clone(),
            None => {
                body.as_object_mut().map(|o| o.remove(&f));
            }
        }
    }
    Ok(())
}

impl Logging {
    /// Records of type `ty` directly under `collection` (`.../sinks/`), by id.
    pub(crate) fn records(
        &self,
        ctx: &RequestContext,
        ty: &str,
        collection: &str,
    ) -> Vec<CrudRecord> {
        let mut all = self
            .generic
            .engine()
            .list_all_with_id_prefix(&ctx.sandbox, collection);
        all.retain(|r| r.resource_type == ty && !r.id[collection.len()..].contains('/'));
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        body: &Value,
    ) -> Result<bool, CloudError> {
        let (parent, name) = id.rsplit_once('/').unwrap_or(("", id));
        let parent = parent.rsplit_once('/').map_or("", |p| p.0);
        let target = CrudTarget {
            id: id.to_string(),
            name: name.to_string(),
            parent: parent.to_string(),
        };
        Ok(self
            .generic
            .engine()
            .create(&ctx.sandbox, ty, &target, body.clone())?
            .is_some())
    }

    fn config_record(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, ty, id)
            .ok_or_else(|| not_found(id))
    }

    fn timestamp(&self) -> String {
        mcle_cloud_gcp::ts(self.host.clock.now())
    }

    /// A finished long-running operation answering with `response`.
    fn finished(
        &self,
        ctx: &RequestContext,
        location: &str,
        kind: &str,
        mut response: Value,
    ) -> Result<Value, CloudError> {
        let id = format!("{location}/operations/{}", self.host.ids.hex(16));
        response["@type"] = json!(format!("{TYPES}.{kind}"));
        let body = json!({"name": id, "done": true, "response": response});
        self.insert(ctx, OPERATION, &id, &body)?;
        Ok(body)
    }

    /// `_Default` and `_Required` exist in every project without being created.
    fn bucket_body(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        if let Some(r) = self.generic.engine().get(&ctx.sandbox, BUCKET, id) {
            return Ok(r.body);
        }
        let days = match id.rsplit_once("/locations/global/buckets/") {
            Some((_, "_Default")) => 30,
            Some((_, "_Required")) => 400,
            _ => return Err(not_found(id)),
        };
        Ok(json!({
            "name": id,
            "retentionDays": days,
            "lifecycleState": "ACTIVE",
            "locked": days == 400,
        }))
    }

    fn view_body(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        if let Some(r) = self.generic.engine().get(&ctx.sandbox, VIEW, id) {
            return Ok(r.body);
        }
        let (bucket, view) = id.rsplit_once("/views/").unwrap_or_default();
        self.bucket_body(ctx, bucket)?;
        match view {
            "_AllLogs" => Ok(json!({"name": id})),
            "_Default" if bucket.ends_with("/_Default") => Ok(json!({"name": id})),
            _ => Err(not_found(id)),
        }
    }

    pub(crate) fn config(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let parent = parent_of(input);
        let param = |name: &str| input.param(name).unwrap_or_default().to_string();
        let verb = op.rsplit('.').next().unwrap_or_default();
        let mask = mcle_cloud_gcp::query(input, "updateMask").unwrap_or_default();
        let sb = &ctx.sandbox;
        let engine = self.generic.engine();

        if op.contains(".views.") || op.contains(".links.") {
            let bucket = format!("{parent}/buckets/{}", param("bucketsId"));
            let held = self.bucket_body(ctx, &bucket)?;
            if op.contains(".links.") {
                return self.link(ctx, verb, &parent, &bucket, &held, input);
            }
            let view = format!("{bucket}/views/{}", param("viewsId"));
            return match verb {
                "create" => {
                    let id = input
                        .query("viewId")
                        .filter(|v| !v.is_empty())
                        .ok_or_else(|| invalid("viewId is required"))?;
                    check_filter(&input.body["filter"])?;
                    let id = format!("{bucket}/views/{id}");
                    let mut body = input.body.clone();
                    body["name"] = json!(id);
                    body["createTime"] = json!(self.timestamp());
                    body["updateTime"] = body["createTime"].clone();
                    if self.view_body(ctx, &id).is_ok() || !self.insert(ctx, VIEW, &id, &body)? {
                        return Err(exists(&id));
                    }
                    Ok(body)
                }
                "get" => self.view_body(ctx, &view),
                "list" if op.ends_with(".logs.list") => {
                    self.view_body(ctx, &view)?;
                    let logs = self.log_names(ctx, &param("projectsId"));
                    Ok(page(
                        input,
                        "logNames",
                        logs.into_iter().map(Value::from).collect(),
                    ))
                }
                "list" => {
                    let mut all: Vec<Value> = ["_AllLogs", "_Default"]
                        .iter()
                        .map(|v| format!("{bucket}/views/{v}"))
                        .filter_map(|v| self.view_body(ctx, &v).ok())
                        .collect();
                    let own = self.records(ctx, VIEW, &format!("{bucket}/views/"));
                    all.extend(
                        own.into_iter()
                            .map(|r| r.body)
                            .filter(|b| !all.iter().any(|a| a["name"] == b["name"]))
                            .collect::<Vec<_>>(),
                    );
                    Ok(page(input, "views", all))
                }
                "patch" => {
                    let record = self.config_record(ctx, VIEW, &view)?;
                    let mut body = record.body.clone();
                    merge(&mut body, &input.body, mask, &["filter", "description"])?;
                    check_filter(&body["filter"])?;
                    body["updateTime"] = json!(self.timestamp());
                    Ok(engine.replace(sb, record, body)?.body)
                }
                "delete" => {
                    self.config_record(ctx, VIEW, &view)?;
                    engine.delete(sb, VIEW, &view);
                    Ok(json!({}))
                }
                "getIamPolicy" | "setIamPolicy" | "testIamPermissions" => {
                    self.view_body(ctx, &view)?;
                    match iam::serve_policy_op(&self.host, ctx, op, &view, input) {
                        Some(out) => match out?.body {
                            mcle_sdk::Body::Json(v) => Ok(v),
                            _ => Ok(json!({})),
                        },
                        None => Err(CloudError::not_implemented("logging", op)),
                    }
                }
                _ => Err(CloudError::not_implemented("logging", op)),
            };
        }

        if op.contains("locations.operations.") {
            let id = format!("{parent}/operations/{}", param("operationsId"));
            return match verb {
                "get" => Ok(self.config_record(ctx, OPERATION, &id)?.body),
                "list" => {
                    let items = self.records(ctx, OPERATION, &format!("{parent}/operations/"));
                    Ok(page(
                        input,
                        "operations",
                        items.into_iter().map(|r| r.body).collect(),
                    ))
                }
                // Operations are finished when they are answered.
                _ => {
                    self.config_record(ctx, OPERATION, &id)?;
                    Ok(json!({}))
                }
            };
        }

        if op.contains("buckets.") {
            return self.bucket(ctx, verb, &parent, &param("bucketsId"), input);
        }

        if op.contains("locations.") {
            let location = |id: &str, name: String| json!({"name": name, "locationId": id});
            return Ok(match verb {
                "get" => location(&param("locationsId"), parent),
                _ => {
                    let all = ["global", "us", "eu", "us-central1", "europe-west1"];
                    let items = all
                        .iter()
                        .map(|l| location(l, format!("{parent}/locations/{l}")))
                        .collect();
                    page(input, "locations", items)
                }
            });
        }

        let (ty, collection, fields, id_param): (_, _, &[&str], _) = if op.contains("sinks.") {
            (SINK, "sinks", &SINK_FIELDS, "sinksId")
        } else {
            (
                EXCLUSION,
                "exclusions",
                &["filter", "description", "disabled"],
                "exclusionsId",
            )
        };
        let base = format!("{parent}/{collection}/");
        let id = format!("{base}{}", param(id_param));
        match verb {
            "create" => {
                let short = input.body["name"].as_str().unwrap_or_default();
                if short.is_empty() || short.contains('/') {
                    return Err(invalid(format!("Invalid name: {short:?}")));
                }
                let id = format!("{base}{short}");
                let mut body = input.body.clone();
                body["createTime"] = json!(self.timestamp());
                body["updateTime"] = body["createTime"].clone();
                if ty == SINK {
                    check_sink(&body)?;
                    body["writerIdentity"] = json!(writer_identity(&parent, short, input));
                    body["outputVersionFormat"] = json!("V2");
                } else {
                    check_filter(&body["filter"])?;
                }
                if !self.insert(ctx, ty, &id, &body)? {
                    return Err(exists(&id));
                }
                Ok(body)
            }
            "get" => Ok(self.config_record(ctx, ty, &id)?.body),
            "list" => {
                let items = self.records(ctx, ty, &base);
                Ok(page(
                    input,
                    collection,
                    items.into_iter().map(|r| r.body).collect(),
                ))
            }
            "patch" | "update" => {
                let record = self.config_record(ctx, ty, &id)?;
                let mut body = record.body.clone();
                if verb == "update"
                    && ty == SINK
                    && mask.is_empty()
                    && input.body["destination"].is_null()
                {
                    return Err(invalid("Sink must have a destination"));
                }
                merge(&mut body, &input.body, mask, fields)?;
                if ty == SINK {
                    check_sink(&body)?;
                } else {
                    check_filter(&body["filter"])?;
                }
                body["updateTime"] = json!(self.timestamp());
                Ok(engine.replace(sb, record, body)?.body)
            }
            "delete" => {
                self.config_record(ctx, ty, &id)?;
                engine.delete(sb, ty, &id);
                Ok(json!({}))
            }
            _ => Err(CloudError::not_implemented("logging", op)),
        }
    }

    fn bucket(
        &self,
        ctx: &RequestContext,
        verb: &str,
        location: &str,
        bucket: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        const FIELDS: [&str; 7] = [
            "description",
            "retentionDays",
            "locked",
            "analyticsEnabled",
            "restrictedFields",
            "indexConfigs",
            "cmekSettings",
        ];
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let id = format!("{location}/buckets/{bucket}");
        let check_days = |b: &Value| match b["retentionDays"].as_i64() {
            Some(d) if !(1..=3650).contains(&d) => {
                Err(invalid("retentionDays must be between 1 and 3650"))
            }
            _ => Ok(()),
        };
        match verb {
            "create" | "createAsync" => {
                let short = input
                    .query("bucketId")
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("bucketId is required"))?;
                let id = format!("{location}/buckets/{short}");
                let mut body = input.body.clone();
                if !body.is_object() {
                    body = json!({});
                }
                check_days(&body)?;
                body["name"] = json!(id);
                body["lifecycleState"] = json!("ACTIVE");
                body["createTime"] = json!(self.timestamp());
                body["updateTime"] = body["createTime"].clone();
                if body["retentionDays"].is_null() {
                    body["retentionDays"] = json!(30);
                }
                if self.bucket_body(ctx, &id).is_ok() || !self.insert(ctx, BUCKET, &id, &body)? {
                    return Err(exists(&id));
                }
                if verb == "createAsync" {
                    return self.finished(ctx, location, "LogBucket", body);
                }
                Ok(body)
            }
            "get" => self.bucket_body(ctx, &id),
            "list" => {
                // `locations/-` lists every location's buckets.
                let (above, any) = match location.strip_suffix("/locations/-") {
                    Some(above) => (above.to_string(), true),
                    None => (location.to_string(), false),
                };
                let mut all: Vec<Value> = Vec::new();
                if any || location.ends_with("/global") {
                    for b in ["_Default", "_Required"] {
                        let global = if any {
                            format!("{above}/locations/global/buckets/{b}")
                        } else {
                            format!("{above}/buckets/{b}")
                        };
                        all.extend(self.bucket_body(ctx, &global));
                    }
                }
                let prefix = if any {
                    format!("{above}/locations/")
                } else {
                    format!("{above}/buckets/")
                };
                for r in engine.list_all_with_id_prefix(sb, &prefix) {
                    if r.resource_type == BUCKET && !all.iter().any(|a| a["name"] == r.body["name"])
                    {
                        all.push(r.body);
                    }
                }
                Ok(page(input, "buckets", all))
            }
            "patch" | "updateAsync" => {
                let mut body = self.bucket_body(ctx, &id)?;
                let mask = mcle_cloud_gcp::query(input, "updateMask").unwrap_or_default();
                if mask.is_empty() {
                    return Err(invalid("updateMask is required"));
                }
                if bucket == "_Required" {
                    return Err(precondition("The _Required bucket cannot be changed."));
                }
                if body["locked"] == json!(true) {
                    return Err(precondition("The bucket is locked."));
                }
                merge(&mut body, &input.body, mask, &FIELDS)?;
                check_days(&body)?;
                body["updateTime"] = json!(self.timestamp());
                match engine.get(sb, BUCKET, &id) {
                    Some(record) => {
                        engine.replace(sb, record, body.clone())?;
                    }
                    None => {
                        self.insert(ctx, BUCKET, &id, &body)?;
                    }
                }
                if verb == "updateAsync" {
                    return self.finished(ctx, location, "LogBucket", body);
                }
                Ok(body)
            }
            "delete" | "undelete" => {
                if bucket.starts_with('_') {
                    return Err(precondition("This bucket cannot be deleted."));
                }
                let record = self.config_record(ctx, BUCKET, &id)?;
                let mut body = record.body.clone();
                let deleting = verb == "delete";
                if deleting && body["locked"] == json!(true) {
                    return Err(precondition("The bucket is locked."));
                }
                if !deleting && body["lifecycleState"] != "DELETE_REQUESTED" {
                    return Err(precondition("The bucket is not deleted."));
                }
                body["lifecycleState"] = json!(if deleting {
                    "DELETE_REQUESTED"
                } else {
                    "ACTIVE"
                });
                engine.replace(sb, record, body)?;
                Ok(json!({}))
            }
            _ => Err(CloudError::not_implemented("logging", verb)),
        }
    }

    fn link(
        &self,
        ctx: &RequestContext,
        verb: &str,
        location: &str,
        bucket: &str,
        held: &Value,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let engine = self.generic.engine();
        let id = format!(
            "{bucket}/links/{}",
            input.param("linksId").unwrap_or_default()
        );
        match verb {
            "create" => {
                if held["analyticsEnabled"] != json!(true) {
                    return Err(precondition("The bucket must have analytics enabled."));
                }
                let short = input
                    .query("linkId")
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("linkId is required"))?;
                let id = format!("{bucket}/links/{short}");
                let project = bucket.split('/').nth(1).unwrap_or_default();
                let mut body = json!({
                    "name": id,
                    "createTime": self.timestamp(),
                    "lifecycleState": "ACTIVE",
                    "bigqueryDataset": {"datasetId": format!(
                        "bigquery.googleapis.com/projects/{project}/datasets/{short}"
                    )},
                });
                if let Some(d) = input.body["description"].as_str() {
                    body["description"] = json!(d);
                }
                if !self.insert(ctx, LINK, &id, &body)? {
                    return Err(exists(&id));
                }
                self.finished(ctx, location, "Link", body)
            }
            "get" => Ok(self.config_record(ctx, LINK, &id)?.body),
            "list" => {
                let items = self.records(ctx, LINK, &format!("{bucket}/links/"));
                Ok(page(
                    input,
                    "links",
                    items.into_iter().map(|r| r.body).collect(),
                ))
            }
            "delete" => {
                let body = self.config_record(ctx, LINK, &id)?.body;
                engine.delete(&ctx.sandbox, LINK, &id);
                self.finished(ctx, location, "Link", body)
            }
            _ => Err(CloudError::not_implemented("logging", verb)),
        }
    }
}

/// The identity a sink writes as: the project's logging service account, or one of its own
/// with `uniqueWriterIdentity`.
fn writer_identity(parent: &str, sink: &str, input: &OpInput) -> String {
    let id = parent.split('/').nth(1).unwrap_or_default();
    let number = if parent.starts_with("projects/") {
        project_number(id)
    } else {
        id.to_string()
    };
    let unique = input
        .query("uniqueWriterIdentity")
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    if unique {
        format!("serviceAccount:service-{number}-{sink}@gcp-sa-logging.iam.gserviceaccount.com")
    } else {
        format!("serviceAccount:service-{number}@gcp-sa-logging.iam.gserviceaccount.com")
    }
}
