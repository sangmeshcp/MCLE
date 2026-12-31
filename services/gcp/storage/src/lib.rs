#![forbid(unsafe_code)]

mod acl;
mod convert;
mod events;
mod extras;
#[path = "../gen/mod.rs"]
pub mod gen;
mod grpc;
mod guard;
mod objects;

use mcle_cloud_gcp::{iam, ts};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, MessageSink, MessageSource, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest, StreamOp,
};
use serde_json::{json, Value};
use std::sync::Arc;

const BUCKET: &str = "bucket";
const NOTIFICATION: &str = "notification";
const BASE: &str = "https://storage.googleapis.com/storage/v1";
/// Cloud Storage JSON API: buckets (names are global across projects), bucket IAM and objects.
pub struct Storage {
    engine: CrudEngine,
    host: Host,
    objects: objects::Objects,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    let facade = Arc::new(Storage {
        engine: CrudEngine::new(host),
        host: host.clone(),
        objects: objects::Objects::new(host),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&facade);
    mcle_engine_pubsub::relay::on(
        host,
        "storage",
        "gcp:storage:AppendLog",
        move |ctx, input| {
            let Some(storage) = handler.upgrade() else {
                return Ok(());
            };
            let text = |k: &str| input[k].as_str().unwrap_or_default();
            let bucket = storage.object_bucket(ctx, text("bucket"))?;
            storage
                .objects
                .append_line(ctx, bucket, text("object"), text("line"))
        },
    );
    facade
}

fn error(kind: ErrorKind, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
}

impl Storage {
    fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    fn bucket(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, BUCKET, name)
            .ok_or_else(|| error(ErrorKind::NotFound, "The specified bucket does not exist."))
    }

    fn insert_bucket(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let name = input.body["name"]
            .as_str()
            .ok_or_else(|| error(ErrorKind::InvalidArgument, "Required"))?
            .to_string();
        if !valid_bucket_name(&name) {
            return Err(error(ErrorKind::InvalidArgument, "Invalid bucket name"));
        }
        let project = input
            .query("project")
            .unwrap_or(mcle_cloud_gcp::DEFAULT_PROJECT);
        let now = self.now();
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let location = b
            .get("location")
            .and_then(Value::as_str)
            .unwrap_or("US")
            .to_ascii_uppercase();
        let location_type = if location.contains('-') {
            "region"
        } else {
            "multi-region"
        };
        let defaults = json!({
            "kind": "storage#bucket",
            "id": name,
            "selfLink": format!("{BASE}/b/{name}"),
            "projectNumber": iam::register_project(&self.host, &ctx.sandbox, project),
            "metageneration": "1",
            "location": location,
            "locationType": location_type,
            "storageClass": "STANDARD",
            "rpo": "DEFAULT",
            "timeCreated": now,
            "updated": now,
            "iamConfiguration": {
                "bucketPolicyOnly": {"enabled": false},
                "uniformBucketLevelAccess": {"enabled": false},
                "publicAccessPrevention": "inherited",
            },
            "softDeletePolicy": {"retentionDurationSeconds": "604800", "effectiveTime": now},
        });
        b.insert("location".into(), json!(location));
        for (k, v) in defaults.as_object().into_iter().flatten() {
            b.entry(k.clone()).or_insert(v.clone());
        }
        b.insert("etag".into(), json!(self.host.ids.hex(8)));
        b.insert(
            "generation".into(),
            json!((self.host.clock.now().unix_timestamp_nanos() / 1000).to_string()),
        );
        if crate::flag(input, "enableObjectRetention") {
            b.insert("objectRetention".into(), json!({"mode": "Enabled"}));
        }
        let number = b["projectNumber"].as_str().unwrap_or_default().to_string();
        let enabled = b["iamConfiguration"]["uniformBucketLevelAccess"]["enabled"] == json!(true);
        if let Some(default) = requested_default_acl(&input.body, input, enabled, &number)? {
            b.insert("defaultObjectAcl".into(), json!(default));
        }
        if let Some(policy) = b.get_mut("retentionPolicy").filter(|p| p.is_object()) {
            policy["effectiveTime"] = json!(now);
            policy["isLocked"] = json!(false);
        }
        let t = CrudTarget {
            id: name.clone(),
            name,
            parent: format!("projects/{project}/buckets/"),
        };
        let rec = self
            .engine
            .create(&ctx.sandbox, BUCKET, &t, Value::Object(b))?
            .ok_or_else(|| {
                error(
                    ErrorKind::Conflict,
                    "Your previous request to create the named bucket succeeded and you already own it.",
                )
            })?;
        iam::set_names(
            &self.host,
            &ctx.sandbox,
            &format!("projects/_/buckets/{}", t.id),
            &[format!("projects/{project}")],
        )?;
        Ok(rec.body)
    }

    fn update_bucket(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
        replace: bool,
    ) -> Result<Value, CloudError> {
        let rec = self.bucket(ctx, name)?;
        check_metageneration(input, &rec.body)?;
        let locked = &rec.body["retentionPolicy"];
        if locked["isLocked"] == json!(true) {
            let new = input.body.get("retentionPolicy");
            let shorter = new.is_some_and(|p| {
                seconds_of(&p["retentionPeriod"]) < seconds_of(&locked["retentionPeriod"])
            });
            if shorter || (replace && new.is_none()) {
                return Err(error(
                    ErrorKind::AccessDenied,
                    "A locked retention policy cannot be reduced or removed.",
                ));
            }
        }
        let mut body = rec.body.clone();
        let mut src = input.body.as_object().cloned().unwrap_or_default();
        let becomes_uniform = src
            .get("iamConfiguration")
            .is_some_and(|c| c["uniformBucketLevelAccess"]["enabled"] == json!(true))
            || uniform(&rec.body);
        if let Some(default) =
            requested_default_acl(&input.body, input, becomes_uniform, &number_of(&rec.body))?
        {
            src.insert("defaultObjectAcl".into(), json!(default));
        }
        if let Some(dst) = body.as_object_mut() {
            if replace {
                for k in [
                    "labels",
                    "versioning",
                    "lifecycle",
                    "cors",
                    "website",
                    "logging",
                ] {
                    if !src.contains_key(k) {
                        dst.remove(k);
                    }
                }
            }
            for (k, v) in src {
                if v.is_null() {
                    dst.remove(&k);
                } else if k == "labels" && !replace {
                    let labels = dst.entry("labels").or_insert_with(|| json!({}));
                    for (lk, lv) in v.as_object().into_iter().flatten() {
                        if lv.is_null() {
                            labels.as_object_mut().map(|l| l.remove(lk));
                        } else {
                            labels[lk] = lv.clone();
                        }
                    }
                } else if k == "retentionPolicy" {
                    let mut policy = v;
                    policy["effectiveTime"] = json!(self.now());
                    policy["isLocked"] = dst
                        .get("retentionPolicy")
                        .map_or(json!(false), |p| p["isLocked"].clone());
                    dst.insert(k, policy);
                } else if !matches!(k.as_str(), "name" | "id" | "kind" | "projectNumber") {
                    dst.insert(k, v);
                }
            }
            let gen = dst["metageneration"]
                .as_str()
                .and_then(|g| g.parse::<u64>().ok())
                .unwrap_or(1);
            dst.insert("metageneration".into(), json!((gen + 1).to_string()));
            dst.insert("updated".into(), json!(self.now()));
            dst.insert("etag".into(), json!(self.host.ids.hex(8)));
        }
        Ok(self.engine.replace(&ctx.sandbox, rec, body)?.body)
    }

    /// A bucket as a response shows it: ACLs only in a full projection.
    fn bucket_view(mut b: Value, full: bool) -> Value {
        let show = full && !uniform(&b);
        let default: Vec<Value> = default_object_acl(&b)
            .iter()
            .map(|e| acl::resource(e, &Default::default()))
            .collect();
        if let Some(o) = b.as_object_mut() {
            o.remove("defaultObjectAcl");
            if show {
                o.insert("defaultObjectAcl".into(), json!(default));
            } else {
                o.remove("acl");
            }
        }
        b
    }

    /// `defaultObjectAccessControls.*`.
    fn default_access_controls(
        &self,
        ctx: &RequestContext,
        op: &str,
        bucket: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let rec = self.bucket(ctx, bucket)?;
        let verb = op.rsplit('.').next().unwrap_or_default();
        acl::refuse_uniform(
            uniform(&rec.body),
            match verb {
                "get" | "list" => "get",
                "insert" => "insert",
                "delete" => "delete",
                _ => "update",
            },
        )?;
        let mut list = default_object_acl(&rec.body);
        let entity = input.param("entity").map(acl::entity).transpose()?;
        let at = |list: &[Value]| {
            list.iter()
                .position(|e| e["entity"].as_str() == entity.as_deref())
        };
        let view = |e: &Value| acl::resource(e, &Default::default());
        let changed = match verb {
            "list" => {
                check_metageneration(input, &rec.body)?;
                let items: Vec<Value> = list.iter().map(view).collect();
                return Ok(OpOutput::json(
                    json!({"kind": "storage#objectAccessControls", "items": items}),
                ));
            }
            "get" => {
                let i = at(&list).ok_or_else(acl::not_found)?;
                return Ok(OpOutput::json(view(&list[i])));
            }
            "insert" => {
                let new = acl::entry(&input.body)?;
                acl::put(&mut list, new.clone());
                Some(new)
            }
            "patch" | "update" => {
                let i = at(&list).ok_or_else(acl::not_found)?;
                let mut new = list[i].clone();
                if let Some(role) = input.body.get("role").filter(|r| !r.is_null()) {
                    new["role"] = role.clone();
                }
                let new = acl::entry(&new)?;
                list[i] = new.clone();
                Some(new)
            }
            _ => {
                list.remove(at(&list).ok_or_else(acl::not_found)?);
                None
            }
        };
        let mut body = rec.body.clone();
        let generation = body["metageneration"]
            .as_str()
            .and_then(|g| g.parse::<u64>().ok())
            .unwrap_or(1);
        body["defaultObjectAcl"] = json!(list);
        body["metageneration"] = json!((generation + 1).to_string());
        body["updated"] = json!(self.now());
        body["etag"] = json!(self.host.ids.hex(8));
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(match changed {
            Some(e) => OpOutput::json(view(&e)),
            None => OpOutput::empty(204),
        })
    }

    fn object_bucket(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<objects::Bucket, CloudError> {
        let b = self.bucket(ctx, name)?.body;
        Ok(objects::Bucket {
            name: name.to_string(),
            versioning: b.pointer("/versioning/enabled") == Some(&json!(true)),
            storage_class: b["storageClass"].clone(),
            notifications: self
                .engine
                .list(&ctx.sandbox, NOTIFICATION, &format!("{name}/"))
                .into_iter()
                .map(|r| r.body)
                .collect(),
            lifecycle: b
                .pointer("/lifecycle/rule")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            soft_delete_seconds: seconds_of(&b["softDeletePolicy"]["retentionDurationSeconds"])
                .unwrap_or(0),
            retention_seconds: seconds_of(&b["retentionPolicy"]["retentionPeriod"]),
            default_event_based_hold: b["defaultEventBasedHold"] == json!(true),
            object_retention: b.pointer("/objectRetention/mode") == Some(&json!("Enabled")),
            uniform: uniform(&b),
            project_number: number_of(&b),
            default_object_acl: default_object_acl(&b),
        })
    }

    fn notification(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        id: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.bucket(ctx, bucket)?;
        self.engine
            .get(&ctx.sandbox, NOTIFICATION, &format!("{bucket}/{id}"))
            .ok_or_else(|| error(ErrorKind::NotFound, "Not Found"))
    }

    fn insert_notification(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        self.bucket(ctx, bucket)?;
        let body = &input.body;
        let topic = body["topic"].as_str().unwrap_or_default();
        let short = events::topic_name(topic);
        let parts: Vec<&str> = short.split('/').collect();
        if parts.len() != 4 || parts[0] != "projects" || parts[2] != "topics" {
            return Err(error(
                ErrorKind::InvalidArgument,
                "Invalid Google Cloud Pub/Sub topic. It should look like '//pubsub.googleapis.com/projects/*/topics/*'.",
            ));
        }
        let format = body["payload_format"].as_str().unwrap_or("JSON_API_V1");
        if !matches!(format, "JSON_API_V1" | "NONE") {
            return Err(error(
                ErrorKind::InvalidArgument,
                format!("Invalid argument: payload_format {format}"),
            ));
        }
        for t in body["event_types"].as_array().into_iter().flatten() {
            if !t.as_str().is_some_and(|t| events::EVENT_TYPES.contains(&t)) {
                return Err(error(
                    ErrorKind::InvalidArgument,
                    format!("Invalid event type: {t}"),
                ));
            }
        }
        let id = (self
            .engine
            .list(&ctx.sandbox, NOTIFICATION, &format!("{bucket}/"))
            .iter()
            .filter_map(|r| r.name.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1)
        .to_string();
        let mut n = json!({
            "kind": "storage#notification",
            "id": id,
            "selfLink": format!("{BASE}/b/{bucket}/notificationConfigs/{id}"),
            "topic": format!("//pubsub.googleapis.com/{short}"),
            "payload_format": format,
            "etag": id,
        });
        for k in ["event_types", "object_name_prefix", "custom_attributes"] {
            if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                n[k] = v.clone();
            }
        }
        let t = CrudTarget {
            id: format!("{bucket}/{id}"),
            name: id,
            parent: format!("{bucket}/"),
        };
        Ok(self
            .engine
            .create(&ctx.sandbox, NOTIFICATION, &t, n)?
            .map(|r| r.body)
            .unwrap_or_default())
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        // Writes read records and write them back, so they take turns; reads do not.
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = (!matches!(input.method.as_str(), "GET" | "HEAD")).then(|| {
            TURN.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let bucket = input.param("bucket").unwrap_or_default().to_string();
        let sb = &ctx.sandbox;
        Ok(OpOutput::json(match op {
            // The service agent that publishes a bucket's notifications.
            "projects.serviceAccount.get" => {
                let number =
                    mcle_cloud_gcp::project_number(input.param("projectId").unwrap_or_default());
                json!({
                    "kind": "storage#serviceAccount",
                    "email_address": format!("service-{number}@gs-project-accounts.iam.gserviceaccount.com"),
                })
            }
            "anywhereCaches.list" => {
                self.bucket(ctx, &bucket)?;
                json!({"kind": "storage#anywhereCaches"})
            }
            "buckets.insert" => {
                let b = self.insert_bucket(ctx, input)?;
                let full = acl::full_projection(input, "defaultObjectAcl")
                    || acl::full_projection(input, "acl");
                Self::bucket_view(b, full)
            }
            "buckets.get" if crate::flag(input, "softDeleted") => {
                let generation = input.query("generation").unwrap_or_default();
                self.soft_bucket(ctx, &bucket, generation)?.body
            }
            "buckets.get" => {
                let rec = self.bucket(ctx, &bucket)?;
                check_metageneration(input, &rec.body)?;
                Self::bucket_view(rec.body, input.query("projection") == Some("full"))
            }
            "buckets.patch" | "buckets.update" => {
                let b = self.update_bucket(ctx, &bucket, input, op == "buckets.update")?;
                let full = acl::full_projection(input, "defaultObjectAcl")
                    || acl::full_projection(input, "acl");
                Self::bucket_view(b, full)
            }
            "buckets.list" => {
                let project = input.query("project").unwrap_or_default();
                let prefix = format!("projects/{project}/buckets/");
                let name_prefix = input.query("prefix").unwrap_or_default();
                let soft = crate::flag(input, "softDeleted");
                let now = self.now();
                let mut items: Vec<Value> = self
                    .engine
                    .list(sb, if soft { extras::SOFT_BUCKET } else { BUCKET }, &prefix)
                    .into_iter()
                    .map(|r| r.body)
                    .filter(|b| !soft || b["hardDeleteTime"].as_str() > Some(now.as_str()))
                    .filter(|b| {
                        b["name"]
                            .as_str()
                            .unwrap_or_default()
                            .starts_with(name_prefix)
                    })
                    .collect();
                items.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                let size = input
                    .query("maxResults")
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|n| *n > 0)
                    .unwrap_or(1000)
                    .min(1000);
                let start = input.query("pageToken").map_or(0, |after| {
                    items.partition_point(|b| b["name"].as_str().unwrap_or_default() <= after)
                });
                let end = start.saturating_add(size).min(items.len());
                let more = end < items.len();
                let full = input.query("projection") == Some("full");
                let shown: Vec<Value> = items[start..end]
                    .iter()
                    .map(|b| Self::bucket_view(b.clone(), full))
                    .collect();
                let mut out = json!({"kind": "storage#buckets", "items": shown});
                if more {
                    out["nextPageToken"] = items[end - 1]["name"].clone();
                }
                out
            }
            "buckets.delete" => {
                let rec = self.bucket(ctx, &bucket)?;
                check_metageneration(input, &rec.body)?;
                let ob = self.object_bucket(ctx, &bucket)?;
                if !self.objects.is_empty(ctx, &ob) {
                    return Err(error(
                        ErrorKind::Conflict,
                        "The bucket you tried to delete is not empty.",
                    ));
                }
                self.engine.delete(sb, BUCKET, &rec.id);
                if ob.soft_delete_seconds > 0 {
                    let now = self.host.clock.now();
                    let until = now.saturating_add(time::Duration::seconds(ob.soft_delete_seconds));
                    let mut body = rec.body.clone();
                    body["softDeleteTime"] = json!(ts(now));
                    body["hardDeleteTime"] = json!(ts(until));
                    let target = CrudTarget {
                        id: format!("{bucket}/{}", body["generation"].as_str().unwrap_or("1")),
                        name: bucket.clone(),
                        parent: rec.parent.clone(),
                    };
                    self.engine.create(sb, extras::SOFT_BUCKET, &target, body)?;
                } else {
                    self.objects.purge_soft(ctx, &ob);
                }
                iam::remove_names(&self.host, sb, &format!("projects/_/buckets/{bucket}"));
                self.objects.purge(ctx, &ob);
                for n in self.engine.list(sb, NOTIFICATION, &format!("{bucket}/")) {
                    self.engine.delete(sb, NOTIFICATION, &n.id);
                }
                return Ok(OpOutput::empty(204));
            }
            "buckets.getIamPolicy" | "buckets.setIamPolicy" => {
                self.bucket(ctx, &bucket)?;
                let resource = format!("projects/_/buckets/{bucket}");
                let mut policy = if op.ends_with("getIamPolicy") {
                    iam::get_policy(&self.host, sb, &resource)
                } else {
                    iam::set_policy(&self.host, sb, &resource, input.body.clone()).map_err(|e| {
                        if e.kind == ErrorKind::Conflict {
                            precondition_failed()
                        } else {
                            e
                        }
                    })?
                };
                policy["kind"] = json!("storage#policy");
                policy["resourceId"] = json!(resource);
                policy
            }
            "buckets.testIamPermissions" => {
                self.bucket(ctx, &bucket)?;
                let permissions: Vec<&str> = input
                    .query
                    .iter()
                    .filter(|(k, _)| k == "permissions")
                    .map(|(_, v)| v.as_str())
                    .collect();
                let resource = format!("projects/_/buckets/{bucket}");
                let held: Vec<&str> = permissions
                    .into_iter()
                    .filter(|p| {
                        !iam::modelled(&self.host, sb)
                            || !iam::granted(&self.host, sb, &ctx.principal.id, &resource, p)
                                .is_empty()
                    })
                    .collect();
                json!({"kind": "storage#testIamPermissionsResponse", "permissions": held})
            }
            "objects.insert"
            | "objects.insert.media"
            | "objects.insert.resumable"
            | "objects.get"
            | "objects.download"
            | "objects.patch"
            | "objects.update"
            | "objects.delete"
            | "objects.list" => {
                let b = self.object_bucket(ctx, &bucket)?;
                let out = self.objects.serve(ctx, op, &b, input)?;
                if self.hierarchical(ctx, &bucket)? && op.starts_with("objects.insert") {
                    if let mcle_sdk::Body::Json(object) = &out.body {
                        let name = object["name"].as_str().unwrap_or_default();
                        self.create_parents(ctx, &bucket, name)?;
                    }
                }
                return Ok(out);
            }
            "objects.copy" | "objects.rewrite" => {
                let src =
                    self.object_bucket(ctx, input.param("sourceBucket").unwrap_or_default())?;
                let dst =
                    self.object_bucket(ctx, input.param("destinationBucket").unwrap_or_default())?;
                return self.objects.copy(ctx, op, &src, &dst, input);
            }
            o if o.starts_with("objectAccessControls.") => {
                let b = self.object_bucket(ctx, &bucket)?;
                return self.objects.access_controls(ctx, op, &b, input);
            }
            o if o.starts_with("defaultObjectAccessControls.") => {
                return self.default_access_controls(ctx, op, &bucket, input);
            }
            "objects.compose" => {
                let b =
                    self.object_bucket(ctx, input.param("destinationBucket").unwrap_or_default())?;
                return self.objects.compose(ctx, &b, input);
            }
            "notifications.insert" => self.insert_notification(ctx, &bucket, input)?,
            "notifications.get" => {
                self.notification(
                    ctx,
                    &bucket,
                    input.param("notification").unwrap_or_default(),
                )?
                .body
            }
            "notifications.list" => {
                let b = self.object_bucket(ctx, &bucket)?;
                json!({"kind": "storage#notifications", "items": b.notifications})
            }
            "notifications.delete" => {
                let rec = self.notification(
                    ctx,
                    &bucket,
                    input.param("notification").unwrap_or_default(),
                )?;
                self.engine.delete(sb, NOTIFICATION, &rec.id);
                return Ok(OpOutput::empty(204));
            }
            _ => return self.extra(ctx, op, input),
        }))
    }
}

fn uniform(bucket: &Value) -> bool {
    bucket.pointer("/iamConfiguration/uniformBucketLevelAccess/enabled") == Some(&json!(true))
}

fn number_of(bucket: &Value) -> String {
    bucket["projectNumber"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn default_object_acl(bucket: &Value) -> Vec<Value> {
    bucket["defaultObjectAcl"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| acl::project_private(&number_of(bucket)))
}

/// The default object ACL a bucket write asks for, if it asks.
fn requested_default_acl(
    body: &Value,
    input: &OpInput,
    uniform: bool,
    number: &str,
) -> Result<Option<Vec<Value>>, CloudError> {
    let explicit = body.get("defaultObjectAcl").filter(|a| !a.is_null());
    let new = match (input.query("predefinedDefaultObjectAcl"), explicit) {
        (Some(name), _) => acl::predefined(name, number)?,
        (None, Some(a)) => acl::list(a)?,
        (None, None) => return Ok(None),
    };
    // Turning uniform access on may send back an empty ACL.
    if !new.is_empty() {
        acl::refuse_uniform(uniform, "insert")?;
    }
    Ok(Some(new))
}

fn valid_bucket_name(name: &str) -> bool {
    let ok_char =
        |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.');
    let len_ok = if name.contains('.') {
        (3..=222).contains(&name.len()) && name.split('.').all(|part| part.len() <= 63)
    } else {
        (3..=63).contains(&name.len())
    };
    len_ok
        && name.chars().all(ok_char)
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name.ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// A boolean query parameter; the Python client writes `True`.
pub(crate) fn flag(input: &OpInput, name: &str) -> bool {
    input
        .query(name)
        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
}

/// An int64 field, which the API writes as a string.
fn seconds_of(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

fn precondition_failed() -> CloudError {
    CloudError::new(
        ErrorKind::InvalidArgument,
        "At least one of the pre-conditions you specified did not hold.",
    )
    .with_status(412)
    .with_code("FAILED_PRECONDITION")
}

fn check_metageneration(input: &OpInput, body: &Value) -> Result<(), CloudError> {
    let current = body["metageneration"].as_str().unwrap_or("1");
    if let Some(m) = input.query("ifMetagenerationMatch") {
        if m != current {
            return Err(precondition_failed());
        }
    }
    if let Some(m) = input.query("ifMetagenerationNotMatch") {
        if m == current {
            return Err(CloudError::new(ErrorKind::InvalidArgument, "Not Modified")
                .with_status(304)
                .with_code("NOT_MODIFIED"));
        }
    }
    Ok(())
}

#[async_trait::async_trait]
impl ServiceFacade for Storage {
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

    fn stream_ops(&self) -> &'static [StreamOp] {
        grpc::STREAMS
    }

    async fn dispatch_stream(
        &self,
        ctx: &RequestContext,
        _op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        self.grpc(ctx, input, output).await
    }
}
