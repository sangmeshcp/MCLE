//! Managed folders, folders of hierarchical namespace buckets, HMAC keys, soft-deleted
//! buckets and the operations that renames and bulk restores answer with.

use crate::{error, precondition_failed, Storage, BASE, BUCKET};
use mcle_cloud_gcp::{iam, identity};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const MANAGED: &str = "managedFolder";
const FOLDER: &str = "folder";
const OPERATION: &str = "gcsOperation";
const HMAC: &str = "hmacKey";
pub(crate) const SOFT_BUCKET: &str = "softBucket";

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, msg)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::NotFound, msg)
}

fn conflict(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::Conflict, msg)
}

/// Folder names end with a slash and hold no empty segment.
fn folder_name(name: &str) -> Result<String, CloudError> {
    let name = format!("{}/", name.strip_suffix('/').unwrap_or(name));
    if name.len() > 1024 || name.split('/').rev().skip(1).any(str::is_empty) {
        return Err(invalid("Invalid folder name."));
    }
    Ok(name)
}

/// The `kind` list of `items` paged by `pageSize` and `pageToken` (an offset).
fn listed(input: &OpInput, kind: &str, items: Vec<Value>) -> Value {
    let size = input
        .query("pageSize")
        .or_else(|| input.query("maxKeys"))
        .or_else(|| input.query("maxResults"))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1000);
    let start = input
        .query("pageToken")
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = start.saturating_add(size).min(items.len());
    let mut out = json!({"kind": kind, "items": items[start..end]});
    if end < items.len() {
        out["nextPageToken"] = json!(end.to_string());
    }
    out
}

impl Storage {
    fn records(&self, ctx: &RequestContext, ty: &str, bucket: &str) -> Vec<CrudRecord> {
        let mut all = self.engine.list(&ctx.sandbox, ty, &format!("{bucket}/"));
        all.retain(|r| r.parent == format!("{bucket}/"));
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    fn put_folder(
        &self,
        ctx: &RequestContext,
        ty: &str,
        bucket: &str,
        name: &str,
    ) -> Result<Option<Value>, CloudError> {
        let now = self.now();
        let collection = if ty == MANAGED {
            "managedFolders"
        } else {
            "folders"
        };
        let body = json!({
            "kind": format!("storage#{}", ty),
            "id": format!("{bucket}/{name}"),
            "selfLink": format!("{BASE}/b/{bucket}/{collection}/{}", crate::objects::urlencode(name)),
            "bucket": bucket,
            "name": name,
            "metageneration": "1",
            "createTime": now,
            "updateTime": now,
        });
        let target = CrudTarget {
            id: format!("{bucket}/{name}"),
            name: name.to_string(),
            parent: format!("{bucket}/"),
        };
        Ok(self
            .engine
            .create(&ctx.sandbox, ty, &target, body)?
            .map(|r| r.body))
    }

    fn folder(
        &self,
        ctx: &RequestContext,
        ty: &str,
        bucket: &str,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(
                &ctx.sandbox,
                ty,
                &format!("{bucket}/{}", folder_name(name)?),
            )
            .ok_or_else(|| not_found(format!("The folder {name} does not exist.")))
    }

    /// Whether anything, object or folder, lies under `prefix`.
    fn occupied(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        prefix: &str,
    ) -> Result<bool, CloudError> {
        let b = self.object_bucket(ctx, bucket)?;
        Ok(self
            .objects
            .names(ctx, &b)
            .iter()
            .any(|n| n.starts_with(prefix) && n != prefix)
            || self
                .records(ctx, FOLDER, bucket)
                .iter()
                .any(|r| r.name.starts_with(prefix) && r.name != prefix))
    }

    /// The folders that an object named `name` lies in exist in a hierarchical bucket.
    pub(crate) fn create_parents(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        name: &str,
    ) -> Result<(), CloudError> {
        for (at, _) in name.match_indices('/') {
            self.put_folder(ctx, FOLDER, bucket, &name[..=at])?;
        }
        Ok(())
    }

    fn operation(
        &self,
        ctx: &RequestContext,
        bucket: &str,
        response: Value,
    ) -> Result<Value, CloudError> {
        let id = self.host.ids.hex(16);
        let body = json!({
            "kind": "storage#operation",
            "name": format!("projects/_/buckets/{bucket}/operations/{id}"),
            "selfLink": format!("{BASE}/b/{bucket}/operations/{id}"),
            "done": true,
            "response": response,
        });
        let target = CrudTarget {
            id: format!("{bucket}/{id}"),
            name: id,
            parent: format!("{bucket}/"),
        };
        self.engine
            .create(&ctx.sandbox, OPERATION, &target, body.clone())?;
        Ok(body)
    }

    pub(crate) fn extra(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let bucket = input.param("bucket").unwrap_or_default().to_string();
        let sb = &ctx.sandbox;
        if op.starts_with("projects.hmacKeys.") {
            return self.hmac(ctx, op, input);
        }
        Ok(OpOutput::json(match op {
            "managedFolders.insert" => {
                let b = self.bucket(ctx, &bucket)?.body;
                if b.pointer("/iamConfiguration/uniformBucketLevelAccess/enabled")
                    != Some(&json!(true))
                {
                    return Err(invalid(
                        "Managed folders require uniform bucket-level access.",
                    ));
                }
                let name = folder_name(input.body["name"].as_str().unwrap_or_default())?;
                self.put_folder(ctx, MANAGED, &bucket, &name)?
                    .ok_or_else(|| conflict("The managed folder already exists."))?
            }
            "managedFolders.get" | "folders.get" => {
                self.bucket(ctx, &bucket)?;
                let (ty, param) = if op.starts_with('m') {
                    (MANAGED, "managedFolder")
                } else {
                    (FOLDER, "folder")
                };
                self.folder(ctx, ty, &bucket, input.param(param).unwrap_or_default())?
                    .body
            }
            "managedFolders.list" | "folders.list" => {
                self.bucket(ctx, &bucket)?;
                let ty = if op.starts_with('m') { MANAGED } else { FOLDER };
                let prefix = input.query("prefix").unwrap_or_default();
                let delimiter = input.query("delimiter") == Some("/");
                let items = self
                    .records(ctx, ty, &bucket)
                    .into_iter()
                    .filter(|r| {
                        r.name.strip_prefix(prefix).is_some_and(|rest| {
                            !delimiter || rest.trim_end_matches('/').find('/').is_none()
                        })
                    })
                    .map(|r| r.body)
                    .collect();
                listed(input, &format!("storage#{ty}s"), items)
            }
            "managedFolders.delete" => {
                let name = input.param("managedFolder").unwrap_or_default();
                let record = self.folder(ctx, MANAGED, &bucket, name)?;
                if !crate::flag(input, "allowNonEmpty")
                    && self.occupied(ctx, &bucket, &record.name)?
                {
                    return Err(conflict("The managed folder is not empty."));
                }
                self.engine.delete(sb, MANAGED, &record.id);
                let resource =
                    format!("projects/_/buckets/{bucket}/managedFolders/{}", record.name);
                iam::set_policy(&self.host, sb, &resource, json!({}))?;
                return Ok(OpOutput::empty(204));
            }
            "managedFolders.getIamPolicy"
            | "managedFolders.setIamPolicy"
            | "managedFolders.testIamPermissions" => {
                let name = input.param("managedFolder").unwrap_or_default();
                let record = self.folder(ctx, MANAGED, &bucket, name)?;
                let resource =
                    format!("projects/_/buckets/{bucket}/managedFolders/{}", record.name);
                if op.ends_with("testIamPermissions") {
                    let held: Vec<&str> = input
                        .query
                        .iter()
                        .filter(|(k, p)| {
                            k == "permissions"
                                && (!iam::modelled(&self.host, sb)
                                    || !iam::granted(
                                        &self.host,
                                        sb,
                                        &ctx.principal.id,
                                        &resource,
                                        p,
                                    )
                                    .is_empty())
                        })
                        .map(|(_, v)| v.as_str())
                        .collect();
                    json!({"kind": "storage#testIamPermissionsResponse", "permissions": held})
                } else {
                    let mut policy = if op.ends_with("getIamPolicy") {
                        iam::get_policy(&self.host, sb, &resource)
                    } else {
                        iam::set_policy(&self.host, sb, &resource, input.body.clone()).map_err(
                            |e| {
                                if e.kind == ErrorKind::Conflict {
                                    precondition_failed()
                                } else {
                                    e
                                }
                            },
                        )?
                    };
                    policy["kind"] = json!("storage#policy");
                    policy["resourceId"] = json!(resource);
                    policy
                }
            }
            "folders.insert" => {
                if !self.hierarchical(ctx, &bucket)? {
                    return Err(invalid(
                        "Folders need a bucket with hierarchical namespace enabled.",
                    ));
                }
                let name = folder_name(input.body["name"].as_str().unwrap_or_default())?;
                let parent = name.trim_end_matches('/').rsplit_once('/').map(|p| p.0);
                if let Some(parent) = parent {
                    if crate::flag(input, "recursive") {
                        self.create_parents(ctx, &bucket, &format!("{parent}/"))?;
                    } else {
                        self.folder(ctx, FOLDER, &bucket, parent)?;
                    }
                }
                self.put_folder(ctx, FOLDER, &bucket, &name)?
                    .ok_or_else(|| conflict("The folder already exists."))?
            }
            "folders.delete" => {
                let name = input.param("folder").unwrap_or_default();
                let record = self.folder(ctx, FOLDER, &bucket, name)?;
                if self.occupied(ctx, &bucket, &record.name)? {
                    return Err(conflict("The folder you tried to delete is not empty."));
                }
                self.engine.delete(sb, FOLDER, &record.id);
                return Ok(OpOutput::empty(204));
            }
            "folders.rename" => {
                let from = folder_name(input.param("sourceFolder").unwrap_or_default())?;
                let to = folder_name(input.param("destinationFolder").unwrap_or_default())?;
                self.folder(ctx, FOLDER, &bucket, &from)?;
                if to.starts_with(&from) || self.folder(ctx, FOLDER, &bucket, &to).is_ok() {
                    return Err(conflict("The destination folder is not available."));
                }
                let b = self.object_bucket(ctx, &bucket)?;
                for name in self.objects.names(ctx, &b) {
                    if let Some(rest) = name.strip_prefix(&from) {
                        self.objects
                            .rename(ctx, &b, &name, &format!("{to}{rest}"), input)?;
                    }
                }
                for r in self.records(ctx, FOLDER, &bucket) {
                    if let Some(rest) = r.name.strip_prefix(&from) {
                        self.engine.delete(sb, FOLDER, &r.id);
                        self.put_folder(ctx, FOLDER, &bucket, &format!("{to}{rest}"))?;
                    }
                }
                self.create_parents(ctx, &bucket, &to)?;
                let folder = self.folder(ctx, FOLDER, &bucket, &to)?.body;
                self.operation(ctx, &bucket, folder)?
            }
            "objects.restore" => {
                let b = self.object_bucket(ctx, &bucket)?;
                self.objects.restore(ctx, &b, input)?
            }
            "objects.bulkRestore" => {
                let b = self.object_bucket(ctx, &bucket)?;
                let response = self.objects.restore(ctx, &b, input)?;
                self.operation(ctx, &bucket, response)?
            }
            "objects.move" => {
                let b = self.object_bucket(ctx, &bucket)?;
                let from = input.param("sourceObject").unwrap_or_default();
                let to = input.param("destinationObject").unwrap_or_default();
                let v = self.objects.rename(ctx, &b, from, to, input)?;
                self.objects.resource_of(ctx, &b, to, &v)
            }
            "buckets.operations.get" => {
                self.bucket(ctx, &bucket)?;
                let id = input.param("operationId").unwrap_or_default();
                self.engine
                    .get(sb, OPERATION, &format!("{bucket}/{id}"))
                    .ok_or_else(|| not_found("Operation not found."))?
                    .body
            }
            "buckets.operations.list" => {
                self.bucket(ctx, &bucket)?;
                let items = self
                    .records(ctx, OPERATION, &bucket)
                    .into_iter()
                    .map(|r| r.body)
                    .collect::<Vec<_>>();
                json!({"kind": "storage#operations", "operations": items})
            }
            "buckets.getStorageLayout" => {
                let b = self.bucket(ctx, &bucket)?.body;
                json!({
                    "kind": "storage#storageLayout",
                    "bucket": bucket,
                    "location": b["location"],
                    "locationType": b["locationType"],
                    "hierarchicalNamespace": {"enabled": self.hierarchical(ctx, &bucket)?},
                })
            }
            "buckets.lockRetentionPolicy" => {
                let record = self.bucket(ctx, &bucket)?;
                let want = input
                    .query("ifMetagenerationMatch")
                    .ok_or_else(|| invalid("Required parameter: ifMetagenerationMatch"))?;
                if record.body["metageneration"].as_str() != Some(want) {
                    return Err(precondition_failed());
                }
                let mut body = record.body.clone();
                if body["retentionPolicy"].is_null() {
                    return Err(invalid("The bucket has no retention policy to lock."));
                }
                body["retentionPolicy"]["isLocked"] = json!(true);
                let next = want.parse::<u64>().unwrap_or(1) + 1;
                body["metageneration"] = json!(next.to_string());
                self.engine.replace(sb, record, body)?.body
            }
            "buckets.restore" => {
                let generation = input
                    .query("generation")
                    .ok_or_else(|| invalid("Required parameter: generation"))?;
                if self.bucket(ctx, &bucket).is_ok() {
                    return Err(conflict("A live bucket has this name."));
                }
                let record = self.soft_bucket(ctx, &bucket, generation)?;
                let mut body = record.body.clone();
                if let Some(o) = body.as_object_mut() {
                    o.remove("softDeleteTime");
                    o.remove("hardDeleteTime");
                }
                let project = record.parent.clone();
                let target = CrudTarget {
                    id: bucket.clone(),
                    name: bucket.clone(),
                    parent: project.clone(),
                };
                let restored = self
                    .engine
                    .create(sb, BUCKET, &target, body)?
                    .ok_or_else(|| conflict("A live bucket has this name."))?;
                self.engine.delete(sb, SOFT_BUCKET, &record.id);
                if let Some(parent) = project.strip_suffix("/buckets/") {
                    iam::set_names(
                        &self.host,
                        sb,
                        &format!("projects/_/buckets/{bucket}"),
                        &[parent.to_string()],
                    )?;
                }
                restored.body
            }
            _ => return Err(CloudError::not_implemented("storage", op)),
        }))
    }

    pub(crate) fn hierarchical(
        &self,
        ctx: &RequestContext,
        bucket: &str,
    ) -> Result<bool, CloudError> {
        Ok(self
            .bucket(ctx, bucket)?
            .body
            .pointer("/hierarchicalNamespace/enabled")
            == Some(&json!(true)))
    }

    pub(crate) fn soft_bucket(
        &self,
        ctx: &RequestContext,
        name: &str,
        generation: &str,
    ) -> Result<CrudRecord, CloudError> {
        let now = self.now();
        self.engine
            .get(&ctx.sandbox, SOFT_BUCKET, &format!("{name}/{generation}"))
            .filter(|r| r.body["hardDeleteTime"].as_str() > Some(now.as_str()))
            .ok_or_else(|| not_found("The specified bucket does not exist."))
    }

    /// `projects.hmacKeys.*`. The secret is returned once, by `create`.
    fn hmac(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let project = input.param("projectId").unwrap_or_default();
        let parent = format!("projects/{project}/");
        let sb = &ctx.sandbox;
        let find = || {
            let access = input.param("accessId").unwrap_or_default();
            self.engine
                .get(sb, HMAC, &format!("{parent}{access}"))
                .ok_or_else(|| not_found("Access ID not found in this project."))
        };
        Ok(OpOutput::json(match op {
            "projects.hmacKeys.create" => {
                let email = input
                    .query("serviceAccountEmail")
                    .filter(|e| e.contains('@'))
                    .ok_or_else(|| invalid("Required parameter: serviceAccountEmail"))?;
                let access = format!("GOOG1E{}", self.host.ids.alnum(55).to_ascii_uppercase());
                let secret = self.host.ids.alnum(40);
                let now = self.now();
                let metadata = json!({
                    "kind": "storage#hmacKeyMetadata",
                    "id": format!("{project}/{access}"),
                    "selfLink": format!("{BASE}/projects/{project}/hmacKeys/{access}"),
                    "accessId": access,
                    "projectId": project,
                    "serviceAccountEmail": email,
                    "state": "ACTIVE",
                    "timeCreated": now,
                    "updated": now,
                    "etag": self.host.ids.hex(8),
                });
                let target = CrudTarget {
                    id: format!("{parent}{access}"),
                    name: access.clone(),
                    parent: parent.clone(),
                };
                self.engine.create(sb, HMAC, &target, metadata.clone())?;
                identity::hmac_keys(&self.host).put(&Default::default(), &access, &json!(email))?;
                json!({"kind": "storage#hmacKey", "secret": secret, "metadata": metadata})
            }
            "projects.hmacKeys.get" => find()?.body,
            "projects.hmacKeys.list" => {
                let deleted = crate::flag(input, "showDeletedKeys");
                let email = input.query("serviceAccountEmail");
                let mut all = self.engine.list(sb, HMAC, &parent);
                all.sort_by(|a, b| a.id.cmp(&b.id));
                let items = all
                    .into_iter()
                    .map(|r| r.body)
                    .filter(|k| deleted || k["state"] != "DELETED")
                    .filter(|k| email.is_none_or(|e| k["serviceAccountEmail"] == e))
                    .collect();
                listed(input, "storage#hmacKeysMetadata", items)
            }
            "projects.hmacKeys.update" => {
                let record = find()?;
                let state = input.body["state"].as_str().unwrap_or_default();
                if !matches!(state, "ACTIVE" | "INACTIVE") || record.body["state"] == "DELETED" {
                    return Err(invalid("The state of a key is ACTIVE or INACTIVE."));
                }
                if input.body["etag"]
                    .as_str()
                    .is_some_and(|e| record.body["etag"] != e)
                {
                    return Err(precondition_failed());
                }
                let mut body = record.body.clone();
                body["state"] = json!(state);
                body["updated"] = json!(self.now());
                body["etag"] = json!(self.host.ids.hex(8));
                let access = record.name.clone();
                let keys = identity::hmac_keys(&self.host);
                if state == "ACTIVE" {
                    keys.put(&Default::default(), &access, &body["serviceAccountEmail"])?;
                } else {
                    keys.delete(&Default::default(), &access);
                }
                self.engine.replace(sb, record, body)?.body
            }
            "projects.hmacKeys.delete" => {
                let record = find()?;
                if record.body["state"] != "INACTIVE" {
                    return Err(invalid("A key must be INACTIVE to be deleted."));
                }
                let mut body = record.body.clone();
                body["state"] = json!("DELETED");
                self.engine.replace(sb, record, body)?;
                return Ok(OpOutput::empty(204));
            }
            _ => return Err(CloudError::not_implemented("storage", op)),
        }))
    }
}
