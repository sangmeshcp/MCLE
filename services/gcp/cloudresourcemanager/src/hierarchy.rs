//! Organizations, folders and tags of the v3 API. Any numeric id is an organization; folders
//! and tags are records that nothing else is nested in.

use crate::ResourceManager;
use mcle_cloud_gcp::{iam, ts};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const FOLDER: &str = "crm_folder";
const TAG_KEY: &str = "crm_tag_key";
const TAG_VALUE: &str = "crm_tag_value";
const BINDING: &str = "crm_tag_binding";
const ORGANIZATION: &str = "organizations/123456789012";
const TYPES: &str = "type.googleapis.com/google.cloud.resourcemanager.v3";

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("INVALID_ARGUMENT")
}

fn precondition(msg: &str) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg).with_code("FAILED_PRECONDITION")
}

fn not_found(name: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, format!("{name} was not found")).with_code("NOT_FOUND")
}

fn page(input: &OpInput, field: &str, items: Vec<Value>) -> Value {
    let size = input
        .query("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100);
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

fn organization(name: &str, domain: &str) -> Value {
    json!({
        "name": name,
        "displayName": domain,
        "directoryCustomerId": "C0mcle",
        "state": "ACTIVE",
        "createTime": "2024-01-01T00:00:00Z",
        "etag": "W/\"mcle\"",
    })
}

fn is_parent(parent: &str) -> bool {
    parent
        .split_once('/')
        .is_some_and(|(kind, id)| matches!(kind, "organizations" | "folders") && !id.is_empty())
}

impl ResourceManager {
    fn all(&self, ctx: &RequestContext, ty: &str) -> Vec<CrudRecord> {
        let mut all = self.engine.list(&ctx.sandbox, ty, "");
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    fn record(&self, ctx: &RequestContext, ty: &str, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, ty, name)
            .ok_or_else(|| not_found(name))
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        name: &str,
        parent: &str,
        body: &Value,
    ) -> Result<(), CloudError> {
        let target = CrudTarget {
            id: name.to_string(),
            name: name.to_string(),
            parent: parent.to_string(),
        };
        self.engine
            .create(&ctx.sandbox, ty, &target, body.clone())?;
        Ok(())
    }

    /// A finished operation answering with `response`, readable through `operations.get`.
    fn finished(
        &self,
        ctx: &RequestContext,
        kind: &str,
        mut response: Value,
    ) -> Result<Value, CloudError> {
        let name = format!("operations/{}", self.host.ids.hex(20));
        response["@type"] = json!(match kind {
            "Empty" => "type.googleapis.com/google.protobuf.Empty".to_string(),
            _ => format!("{TYPES}.{kind}"),
        });
        let body = json!({"name": name, "done": true, "response": response});
        self.insert(ctx, "crm_operation", &name, "", &body)?;
        Ok(body)
    }

    fn number(&self) -> String {
        mcle_cloud_gcp::digits(&self.host, 12)
    }

    fn now(&self) -> String {
        ts(self.host.clock.now())
    }

    /// Another folder under the same parent may not share a display name.
    fn free_name(
        &self,
        ctx: &RequestContext,
        parent: &str,
        display: &str,
    ) -> Result<(), CloudError> {
        let taken = self
            .all(ctx, FOLDER)
            .iter()
            .any(|f| f.body["parent"] == parent && f.body["displayName"] == display);
        if taken {
            return Err(precondition(
                "The display name is used by another folder under this parent.",
            ));
        }
        Ok(())
    }

    fn policy(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        match iam::serve_policy_op(&self.host, ctx, op, name, input) {
            Some(out) => match out?.body {
                mcle_sdk::io::Body::Json(v) => Ok(v),
                _ => Ok(json!({})),
            },
            None => Err(CloudError::not_implemented("cloudresourcemanager", op)),
        }
    }

    pub(crate) fn hierarchy(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let param = |k: &str| input.param(k).unwrap_or_default();
        let mask = mcle_cloud_gcp::query(input, "updateMask").unwrap_or_default();
        let body = &input.body;
        let text = |k: &str| body[k].as_str().unwrap_or_default();
        let engine = &self.engine;
        let mut parts = op.rsplit('.');
        let verb = parts.next().unwrap_or_default();
        let kind = parts.next().unwrap_or_default();
        let out = match kind {
            "organizations" => {
                let name = format!("organizations/{}", param("organizationsId"));
                match verb {
                    "get" => {
                        if !param("organizationsId").chars().all(|c| c.is_ascii_digit()) {
                            return Err(not_found(&name));
                        }
                        organization(&name, "mcle.example")
                    }
                    "search" => {
                        let query = input
                            .query("query")
                            .or_else(|| input.query("filter"))
                            .or_else(|| body["filter"].as_str())
                            .unwrap_or_default();
                        let domain = query
                            .strip_prefix("domain:")
                            .or_else(|| query.strip_prefix("domain="))
                            .unwrap_or("mcle.example");
                        json!({"organizations": [organization(ORGANIZATION, domain)]})
                    }
                    _ => self.policy(ctx, op, &name, input)?,
                }
            }
            "folders" => {
                let name = format!("folders/{}", param("foldersId"));
                match verb {
                    "create" => {
                        let parent = input.query("parent").unwrap_or_else(|| text("parent"));
                        let display = text("displayName");
                        if !is_parent(parent) || display.is_empty() || display.len() > 30 {
                            return Err(invalid(
                                "A folder needs a parent organization or folder and a displayName of at most 30 characters.",
                            ));
                        }
                        if parent.starts_with("folders/") {
                            self.record(ctx, FOLDER, parent)?;
                        }
                        self.free_name(ctx, parent, display)?;
                        let name = format!("folders/{}", self.number());
                        let now = self.now();
                        let folder = json!({
                            "name": name,
                            "parent": parent,
                            "displayName": display,
                            "state": "ACTIVE",
                            "createTime": now,
                            "updateTime": now,
                            "etag": self.host.ids.hex(8),
                        });
                        self.insert(ctx, FOLDER, &name, parent, &folder)?;
                        iam::set_names(&self.host, sb, &name, &[parent.to_string()])?;
                        self.finished(ctx, "Folder", folder)?
                    }
                    "get" => self.record(ctx, FOLDER, &name)?.body,
                    "list" | "search" => {
                        let parent = input.query("parent").unwrap_or_default();
                        let deleted = input
                            .query("showDeleted")
                            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
                        let query = input.query("query").unwrap_or_default();
                        let (field, want) = query.split_once('=').unwrap_or(("", ""));
                        if !query.is_empty()
                            && !matches!(field, "displayName" | "parent" | "state" | "name")
                        {
                            return Err(invalid("Only one field=value search query is supported."));
                        }
                        let items = self
                            .all(ctx, FOLDER)
                            .into_iter()
                            .map(|r| r.body)
                            .filter(|f| verb == "search" || f["parent"] == parent)
                            .filter(|f| verb == "search" || deleted || f["state"] == "ACTIVE")
                            .filter(|f| field.is_empty() || f[field] == want.trim_matches('"'))
                            .collect();
                        page(input, "folders", items)
                    }
                    "patch" | "delete" | "undelete" | "move" => {
                        let record = self.record(ctx, FOLDER, &name)?;
                        let mut folder = record.body.clone();
                        match verb {
                            "patch" => {
                                if mask.is_empty()
                                    || mask.split(',').any(|f| {
                                        !matches!(f.trim(), "displayName" | "display_name")
                                    })
                                {
                                    return Err(invalid("Only displayName can be updated."));
                                }
                                let parent = folder["parent"].as_str().unwrap_or_default();
                                self.free_name(ctx, parent, text("displayName"))?;
                                folder["displayName"] = body["displayName"].clone();
                            }
                            "move" => {
                                let to = text("destinationParent");
                                if !is_parent(to) || to == name {
                                    return Err(invalid("Invalid destinationParent."));
                                }
                                folder["parent"] = json!(to);
                                iam::set_names(&self.host, sb, &name, &[to.to_string()])?;
                            }
                            "delete" => {
                                let occupied = self.all(ctx, FOLDER).iter().any(|f| {
                                    f.body["parent"] == name && f.body["state"] == "ACTIVE"
                                });
                                if occupied {
                                    return Err(precondition("The folder is not empty."));
                                }
                                folder["state"] = json!("DELETE_REQUESTED");
                                folder["deleteTime"] = json!(self.now());
                            }
                            _ => {
                                folder["state"] = json!("ACTIVE");
                                folder.as_object_mut().map(|o| o.remove("deleteTime"));
                            }
                        }
                        folder["updateTime"] = json!(self.now());
                        engine.replace(sb, record, folder.clone())?;
                        self.finished(ctx, "Folder", folder)?
                    }
                    _ => {
                        self.record(ctx, FOLDER, &name)?;
                        self.policy(ctx, op, &name, input)?
                    }
                }
            }
            "tagKeys" | "tagValues" => {
                let (ty, collection, resource) = if kind == "tagKeys" {
                    (TAG_KEY, "tagKeys", "TagKey")
                } else {
                    (TAG_VALUE, "tagValues", "TagValue")
                };
                let name = format!("{collection}/{}", param(&format!("{collection}Id")));
                match verb {
                    "create" => {
                        let parent = text("parent");
                        let short = text("shortName");
                        if short.is_empty() || short.len() > 63 || short.contains('/') {
                            return Err(invalid("Invalid shortName."));
                        }
                        let namespace = if ty == TAG_KEY {
                            let id = parent
                                .strip_prefix("organizations/")
                                .or_else(|| parent.strip_prefix("projects/"))
                                .ok_or_else(|| {
                                    invalid("A tag key belongs to an organization or project.")
                                })?;
                            id.to_string()
                        } else {
                            let key = self.record(ctx, TAG_KEY, parent)?;
                            key.body["namespacedName"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string()
                        };
                        let taken = self
                            .all(ctx, ty)
                            .iter()
                            .any(|r| r.body["parent"] == parent && r.body["shortName"] == short);
                        if taken {
                            return Err(CloudError::new(
                                ErrorKind::AlreadyExists,
                                format!("{short} already exists under {parent}"),
                            )
                            .with_code("ALREADY_EXISTS"));
                        }
                        let name = format!("{collection}/{}", self.number());
                        let now = self.now();
                        let mut tag = json!({
                            "name": name,
                            "parent": parent,
                            "shortName": short,
                            "namespacedName": format!("{namespace}/{short}"),
                            "createTime": now,
                            "updateTime": now,
                            "etag": self.host.ids.hex(8),
                        });
                        for field in ["description", "purpose", "purposeData"] {
                            if !body[field].is_null() {
                                tag[field] = body[field].clone();
                            }
                        }
                        self.insert(ctx, ty, &name, parent, &tag)?;
                        self.finished(ctx, resource, tag)?
                    }
                    "get" => self.record(ctx, ty, &name)?.body,
                    "list" => {
                        let parent = input.query("parent").unwrap_or_default();
                        let items = self
                            .all(ctx, ty)
                            .into_iter()
                            .map(|r| r.body)
                            .filter(|t| t["parent"] == parent)
                            .collect();
                        page(input, collection, items)
                    }
                    "patch" => {
                        let record = self.record(ctx, ty, &name)?;
                        let mut tag = record.body.clone();
                        for field in mask.split(',').map(str::trim) {
                            match field {
                                "description" => tag["description"] = body["description"].clone(),
                                _ => return Err(invalid("Only description can be updated.")),
                            }
                        }
                        tag["updateTime"] = json!(self.now());
                        engine.replace(sb, record, tag.clone())?;
                        self.finished(ctx, resource, tag)?
                    }
                    "delete" => {
                        let record = self.record(ctx, ty, &name)?;
                        let used = if ty == TAG_KEY {
                            self.all(ctx, TAG_VALUE)
                                .iter()
                                .any(|v| v.body["parent"] == name)
                        } else {
                            self.all(ctx, BINDING)
                                .iter()
                                .any(|b| b.body["tagValue"] == name)
                        };
                        if used {
                            return Err(precondition(
                                "The tag has values or bindings; delete them first.",
                            ));
                        }
                        engine.delete(sb, ty, &name);
                        self.finished(ctx, resource, record.body)?
                    }
                    _ => {
                        self.record(ctx, ty, &name)?;
                        self.policy(ctx, op, &name, input)?
                    }
                }
            }
            "tagBindings" => match verb {
                "create" => {
                    let parent = text("parent");
                    let value = text("tagValue");
                    if !parent.starts_with("//") {
                        return Err(invalid("parent is a full resource name starting with //."));
                    }
                    self.record(ctx, TAG_VALUE, value)?;
                    let encoded = mcle_sdk::util::percent_encode(parent);
                    let name = format!("tagBindings/{encoded}/{value}");
                    if engine.get(sb, BINDING, &name).is_some() {
                        return Err(CloudError::new(
                            ErrorKind::AlreadyExists,
                            "The binding already exists.",
                        )
                        .with_code("ALREADY_EXISTS"));
                    }
                    let binding = json!({"name": name, "parent": parent, "tagValue": value});
                    self.insert(ctx, BINDING, &name, parent, &binding)?;
                    self.finished(ctx, "TagBinding", binding)?
                }
                "list" => {
                    let parent = input.query("parent").unwrap_or_default();
                    let items = self
                        .all(ctx, BINDING)
                        .into_iter()
                        .map(|r| r.body)
                        .filter(|b| b["parent"] == parent)
                        .collect();
                    page(input, "tagBindings", items)
                }
                _ => {
                    // The path holds the name with its parent percent-encoded once.
                    let rest = param("name");
                    let (parent, value) = rest
                        .rsplit_once("/tagValues/")
                        .ok_or_else(|| not_found(rest))?;
                    let parent = mcle_sdk::util::percent_decode(parent);
                    let name = format!(
                        "tagBindings/{}/tagValues/{value}",
                        mcle_sdk::util::percent_encode(&parent)
                    );
                    self.record(ctx, BINDING, &name)?;
                    engine.delete(sb, BINDING, &name);
                    self.finished(ctx, "Empty", json!({}))?
                }
            },
            "operations" => {
                let name = format!("operations/{}", param("operationsId"));
                self.record(ctx, "crm_operation", &name)?.body
            }
            _ => return Err(CloudError::not_implemented("cloudresourcemanager", op)),
        };
        Ok(OpOutput::json(out))
    }
}
