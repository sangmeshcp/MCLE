//! Schemas with their revisions, and the validation of messages published to a topic that
//! names one.

use crate::messages::{invalid, not_found};
use crate::{schema_check, PubSub};
use base64::Engine as _;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const MAX_REVISIONS: usize = 20;

fn precondition(msg: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, msg.into()).with_code("FAILED_PRECONDITION")
}

/// `name@revision` split.
/// The protobuf clients send enums as numbers over REST.
pub(crate) fn name_enums(v: &mut Value) {
    for (field, names) in [
        ("type", ["PROTOCOL_BUFFER", "AVRO"]),
        ("encoding", ["JSON", "BINARY"]),
    ] {
        if let Some(n) = v[field]
            .as_u64()
            .and_then(|n| names.get((n as usize).checked_sub(1)?))
        {
            v[field] = json!(n);
        }
    }
}

/// `name@revision` split.
fn split(name: &str) -> (&str, Option<&str>) {
    match name.split_once('@') {
        Some((n, r)) => (n, Some(r)),
        None => (name, None),
    }
}

fn revisions(r: &CrudRecord) -> Vec<Value> {
    r.body["revisions"].as_array().cloned().unwrap_or_default()
}

/// A revision as the API shows it.
fn view(name: &str, revision: &Value, full: bool) -> Value {
    let mut out = revision.clone();
    out["name"] = json!(name);
    if !full {
        if let Some(o) = out.as_object_mut() {
            o.remove("definition");
        }
    }
    out
}

impl PubSub {
    fn schema(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.record(ctx, "schema", name)
            .ok_or_else(|| not_found(name.rsplit('/').next().unwrap_or(name)))
    }

    fn revision(&self, schema: &Value) -> Result<Value, CloudError> {
        let kind = schema["type"].as_str().unwrap_or_default();
        let definition = schema["definition"].as_str().unwrap_or_default();
        if definition.is_empty() {
            return Err(invalid("Schema definition must not be empty."));
        }
        schema_check::parse(kind, definition)
            .map_err(|e| invalid(format!("Invalid schema definition: {e}")))?;
        Ok(json!({
            "type": kind,
            "definition": definition,
            "revisionId": self.host.ids.uuid().simple().to_string()[..8].to_string(),
            "revisionCreateTime": self.now(),
        }))
    }

    pub(crate) fn schema_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let full = |default: bool| match input.query("view") {
            Some("BASIC") => false,
            Some("FULL") => true,
            _ => default,
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        match op {
            "projects.schemas.create" => {
                let id = input
                    .query("schemaId")
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("schema-{}", self.message_id()));
                let valid = (3..=255).contains(&id.len())
                    && id.starts_with(|c: char| c.is_ascii_alphabetic())
                    && !id.starts_with("goog")
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.~+%".contains(c));
                if !valid {
                    return Err(invalid(format!("Invalid schema id: {id}")));
                }
                let full_name = format!("{name}/schemas/{id}");
                let rev = self.revision(&input.body)?;
                let target = CrudTarget {
                    id: full_name.clone(),
                    name: id,
                    parent: name.to_string(),
                };
                engine
                    .create(sb, "schema", &target, json!({"revisions": [rev]}))?
                    .ok_or_else(|| {
                        CloudError::new(
                            ErrorKind::AlreadyExists,
                            "Resource already exists in the project.",
                        )
                        .with_code("ALREADY_EXISTS")
                    })?;
                Ok(view(&full_name, &rev, true))
            }
            "projects.schemas.get" => {
                let (base, rev) = split(name);
                let all = revisions(&self.schema(ctx, base)?);
                let found = match rev {
                    Some(r) => all.iter().find(|x| x["revisionId"] == r),
                    None => all.last(),
                };
                let found = found.ok_or_else(|| not_found(name))?;
                Ok(view(base, found, full(true)))
            }
            "projects.schemas.list" => {
                let mut all = engine.list(sb, "schema", name);
                all.retain(|r| r.parent == name);
                all.sort_by(|a, b| a.id.cmp(&b.id));
                let items = all
                    .iter()
                    .filter_map(|r| Some(view(&r.id, revisions(r).last()?, full(false))))
                    .collect();
                Ok(page(input, "schemas", items))
            }
            "projects.schemas.listRevisions" => {
                let items = revisions(&self.schema(ctx, name)?)
                    .iter()
                    .rev()
                    .map(|r| view(name, r, full(false)))
                    .collect();
                Ok(page(input, "schemas", items))
            }
            "projects.schemas.commit" | "projects.schemas.rollback" => {
                let record = self.schema(ctx, name)?;
                let mut all = revisions(&record);
                if all.len() >= MAX_REVISIONS {
                    return Err(precondition("The schema has too many revisions."));
                }
                let rev = if op.ends_with("commit") {
                    let rev = self.revision(&input.body["schema"])?;
                    if all.last().is_some_and(|l| l["type"] != rev["type"]) {
                        return Err(invalid("The schema type cannot change between revisions."));
                    }
                    rev
                } else {
                    let want = input.body["revisionId"].as_str().unwrap_or_default();
                    let old = all
                        .iter()
                        .find(|x| x["revisionId"] == want)
                        .ok_or_else(|| not_found(want))?;
                    self.revision(old)?
                };
                all.push(rev.clone());
                engine.replace(sb, record, json!({"revisions": all}))?;
                Ok(view(name, &rev, true))
            }
            "projects.schemas.deleteRevision" => {
                let (base, rev) = split(name);
                let want = rev
                    .or_else(|| input.query("revisionId"))
                    .ok_or_else(|| invalid("A revision id is required."))?;
                let record = self.schema(ctx, base)?;
                let mut all = revisions(&record);
                let at = all
                    .iter()
                    .position(|x| x["revisionId"] == want)
                    .ok_or_else(|| not_found(want))?;
                if all.len() == 1 {
                    return Err(invalid("Cannot delete the only revision of a schema."));
                }
                let gone = all.remove(at);
                engine.replace(sb, record, json!({"revisions": all}))?;
                Ok(view(base, &gone, true))
            }
            "projects.schemas.delete" => {
                self.schema(ctx, name)?;
                engine.delete(sb, "schema", name);
                for mut topic in engine.list(sb, "topic", "") {
                    if topic.body["schemaSettings"]["schema"] == name {
                        let mut body = std::mem::take(&mut topic.body);
                        body["schemaSettings"]["schema"] = json!("_deleted-schema_");
                        engine.replace(sb, topic, body)?;
                    }
                }
                Ok(json!({}))
            }
            "projects.schemas.validate" => {
                self.revision(&input.body["schema"])?;
                Ok(json!({}))
            }
            "projects.schemas.validateMessage" => {
                let revision = match input.body["name"].as_str() {
                    Some(n) if !n.is_empty() => {
                        let (base, rev) = split(n);
                        let all = revisions(&self.schema(ctx, base)?);
                        match rev {
                            Some(r) => all.into_iter().find(|x| x["revisionId"] == r),
                            None => all.into_iter().last(),
                        }
                        .ok_or_else(|| not_found(n))?
                    }
                    _ => self.revision(&input.body["schema"])?,
                };
                let data = decode(&input.body["message"])?;
                let encoding = input.body["encoding"].as_str().unwrap_or_default();
                check(&revision, encoding, &data)
                    .map_err(|e| invalid(format!("Message failed schema validation: {e}")))?;
                Ok(json!({}))
            }
            _ => Err(CloudError::not_implemented("pubsub", op)),
        }
    }

    /// Refuses `schemaSettings` naming a schema that does not exist.
    pub(crate) fn check_schema_settings(
        &self,
        ctx: &RequestContext,
        settings: &Value,
    ) -> Result<(), CloudError> {
        if settings.is_null() || settings.as_object().is_some_and(|o| o.is_empty()) {
            return Ok(());
        }
        self.schema(ctx, settings["schema"].as_str().unwrap_or_default())?;
        match settings["encoding"].as_str() {
            Some("JSON" | "BINARY") => Ok(()),
            _ => Err(invalid(
                "Schema settings need an encoding of JSON or BINARY.",
            )),
        }
    }

    /// The attributes Pub/Sub adds to a message that passes the schema of `topic`; `None` when
    /// the topic has no schema.
    pub(crate) fn validate_published(
        &self,
        ctx: &RequestContext,
        topic: &str,
        message: &Value,
    ) -> Result<Option<[(&'static str, String); 3]>, CloudError> {
        let Some(topic) = self.record(ctx, "topic", topic) else {
            return Ok(None);
        };
        let settings = &topic.body["schemaSettings"];
        let Some(name) = settings["schema"].as_str().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let Some(schema) = self.record(ctx, "schema", name) else {
            return Err(precondition("The schema of the topic has been deleted."));
        };
        let encoding = settings["encoding"].as_str().unwrap_or_default();
        let all = revisions(&schema);
        let bound = |field: &str| {
            let id = settings[field].as_str().filter(|s| !s.is_empty())?;
            all.iter().position(|r| r["revisionId"] == id)
        };
        let first = bound("firstRevisionId").unwrap_or(0);
        let last = bound("lastRevisionId").unwrap_or(all.len().saturating_sub(1));
        let data = decode(message)?;
        let allowed = all.get(first..=last).unwrap_or_default();
        let matched = allowed
            .iter()
            .rev()
            .find(|r| check(r, encoding, &data).is_ok())
            .ok_or_else(|| invalid("Invalid data in message: Message failed schema validation."))?;
        Ok(Some([
            ("googclient_schemaname", name.to_string()),
            ("googclient_schemaencoding", encoding.to_string()),
            (
                "googclient_schemarevisionid",
                matched["revisionId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            ),
        ]))
    }
}

fn decode(message: &Value) -> Result<Vec<u8>, CloudError> {
    base64::engine::general_purpose::STANDARD
        .decode(
            message["data"]
                .as_str()
                .or(message.as_str())
                .unwrap_or_default(),
        )
        .map_err(|_| invalid("Message data is not valid base64."))
}

fn check(revision: &Value, encoding: &str, data: &[u8]) -> Result<(), String> {
    schema_check::parse(
        revision["type"].as_str().unwrap_or_default(),
        revision["definition"].as_str().unwrap_or_default(),
    )?
    .check(encoding, data)
}

/// One page of `items`: `pageSize` (default 100) from the offset in `pageToken`.
pub(crate) fn page(input: &OpInput, field: &str, items: Vec<Value>) -> Value {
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
    if end > start {
        out.insert(field.into(), Value::Array(items[start..end].to_vec()));
    }
    if end < items.len() {
        out.insert("nextPageToken".into(), json!(end.to_string()));
    }
    Value::Object(out)
}
