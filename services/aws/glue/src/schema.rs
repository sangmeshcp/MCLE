//! The schema registry: registries, schemas, their versions and version metadata.

use crate::{avro, exists, invalid, key, missing, page, text, Glue};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;

pub(crate) const REGISTRY: &str = "registry";
pub(crate) const SCHEMA: &str = "schema";
const SCHEMA_VERSION: &str = "schemaversion";
const VERSION_ID: &str = "schemaversionid";
const DEFAULT_REGISTRY: &str = "default-registry";
const MODES: [&str; 8] = [
    "NONE",
    "DISABLED",
    "BACKWARD",
    "BACKWARD_ALL",
    "FORWARD",
    "FORWARD_ALL",
    "FULL",
    "FULL_ALL",
];

fn registry_name(body: &Value, k: &str) -> Result<String, CloudError> {
    let name = text(body, k);
    if name.is_empty()
        || name.len() > 255
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_$#.".contains(c))
    {
        return Err(invalid(format!("{k} is not a valid name.")));
    }
    Ok(name.to_string())
}

/// The version's definition as it is compared: JSON spacing and key order do not count.
fn canonical(definition: &str) -> String {
    serde_json::from_str::<Value>(definition)
        .map_or_else(|_| definition.trim().to_string(), |v| v.to_string())
}

fn validate(format: &str, definition: &str) -> Result<(), String> {
    match format {
        "AVRO" => avro::parse(definition).map(|_| ()),
        "JSON" => match serde_json::from_str::<Value>(definition) {
            Ok(Value::Object(_) | Value::Bool(_)) => Ok(()),
            Ok(_) => Err("a JSON schema is an object or a boolean".into()),
            Err(e) => Err(format!("the schema is not JSON: {e}")),
        },
        _ => Err("MCLE supports the AVRO and JSON data formats only".into()),
    }
}

fn check_mode(format: &str, mode: &str) -> Result<(), CloudError> {
    if !MODES.contains(&mode) {
        return Err(invalid(format!("Unknown compatibility mode {mode}.")));
    }
    if format != "AVRO" && !matches!(mode, "NONE" | "DISABLED") {
        return Err(invalid(format!(
            "MCLE checks compatibility of AVRO schemas only: use NONE or DISABLED for {format}."
        )));
    }
    Ok(())
}

/// Whether `new` may follow `old`, newest last, under `mode`.
fn compatible(mode: &str, new: &str, old: &[String]) -> bool {
    let Ok(new) = avro::parse(new) else {
        return false;
    };
    let kind = mode.trim_end_matches("_ALL");
    if !matches!(kind, "BACKWARD" | "FORWARD" | "FULL") {
        return true;
    }
    let from = if mode.ends_with("_ALL") {
        0
    } else {
        old.len().saturating_sub(1)
    };
    old[from..].iter().all(|o| {
        let Ok(o) = avro::parse(o) else {
            return false;
        };
        let backward = kind == "FORWARD" || avro::can_read(&new, &o);
        let forward = kind == "BACKWARD" || avro::can_read(&o, &new);
        backward && forward
    })
}

impl Glue {
    fn stamp(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    fn registry_of(&self, ctx: &RequestContext, body: &Value) -> Result<String, CloudError> {
        let id = &body["RegistryId"];
        let name = text(id, "RegistryName");
        let arn = text(id, "RegistryArn");
        let name = match (name.is_empty(), arn.is_empty()) {
            (false, true) => name.to_string(),
            (true, false) => arn
                .strip_prefix(&Self::arn(ctx, "registry/"))
                .ok_or_else(|| missing(arn))?
                .to_string(),
            (true, true) => DEFAULT_REGISTRY.to_string(),
            _ => return Err(invalid("Give RegistryName or RegistryArn, not both.")),
        };
        Ok(name)
    }

    fn registry(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, REGISTRY, name, &format!("Registry {name}"))
    }

    /// The `registry/schema` id that `SchemaId` names.
    fn schema_id(ctx: &RequestContext, body: &Value) -> Result<String, CloudError> {
        let id = &body["SchemaId"];
        let arn = text(id, "SchemaArn");
        let name = text(id, "SchemaName");
        match (arn.is_empty(), name.is_empty()) {
            (false, true) => Ok(arn
                .strip_prefix(&Self::arn(ctx, "schema/"))
                .ok_or_else(|| missing(arn))?
                .to_string()),
            (true, false) => {
                let registry = match text(id, "RegistryName") {
                    "" => DEFAULT_REGISTRY,
                    r => r,
                };
                Ok(format!("{registry}/{name}"))
            }
            _ => Err(invalid("SchemaId needs SchemaArn or SchemaName.")),
        }
    }

    fn schema(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.get(ctx, SCHEMA, id, &format!("Schema {id}"))
    }

    fn schema_versions(&self, ctx: &RequestContext, id: &str) -> Vec<Value> {
        self.values(ctx, SCHEMA_VERSION, &format!("{id}/"))
    }

    fn save_version(
        &self,
        ctx: &RequestContext,
        id: &str,
        version: &Value,
    ) -> Result<(), CloudError> {
        let n = version["VersionNumber"].as_u64().unwrap_or(0);
        self.put(
            &ctx.sandbox,
            &key(ctx, SCHEMA_VERSION, &format!("{id}/{n:010}")),
            version,
        )
    }

    /// Adds version `number` of the schema, checked against the versions before it.
    fn add_version(
        &self,
        ctx: &RequestContext,
        id: &str,
        schema: &Value,
        definition: &str,
        number: u64,
    ) -> Result<Value, CloudError> {
        let old: Vec<String> = self
            .schema_versions(ctx, id)
            .iter()
            .filter(|v| v["Status"] == "AVAILABLE")
            .map(|v| text(v, "SchemaDefinition").to_string())
            .collect();
        let ok = old.is_empty() || compatible(text(schema, "Compatibility"), definition, &old);
        let uuid = self.host.ids.uuid().to_string();
        let version = json!({
            "SchemaVersionId": uuid, "SchemaDefinition": definition,
            "DataFormat": schema["DataFormat"], "SchemaArn": schema["SchemaArn"],
            "VersionNumber": number, "Status": if ok { "AVAILABLE" } else { "FAILURE" },
            "CreatedTime": self.stamp(), "Metadata": [],
        });
        self.save_version(ctx, id, &version)?;
        self.put(
            &ctx.sandbox,
            &key(ctx, VERSION_ID, &uuid),
            &json!({"schema": id, "version": number}),
        )?;
        Ok(version)
    }

    /// The version `SchemaVersionId`, or `SchemaId` and `SchemaVersionNumber`, name.
    fn schema_version(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<(String, Value), CloudError> {
        let uuid = text(body, "SchemaVersionId");
        let by_number = !body["SchemaId"].is_null() || !body["SchemaVersionNumber"].is_null();
        let (id, number) = match (uuid.is_empty(), by_number) {
            (false, false) => {
                let found = self.get(ctx, VERSION_ID, uuid, "Schema version")?;
                (
                    text(&found, "schema").to_string(),
                    found["version"].as_u64(),
                )
            }
            (true, true) => {
                let id = Self::schema_id(ctx, body)?;
                self.schema(ctx, &id)?;
                let n = &body["SchemaVersionNumber"];
                if n["LatestVersion"] == true {
                    let latest = self
                        .schema_versions(ctx, &id)
                        .iter()
                        .rev()
                        .find(|v| v["Status"] == "AVAILABLE")
                        .and_then(|v| v["VersionNumber"].as_u64());
                    (id, latest)
                } else {
                    (id, n["VersionNumber"].as_u64())
                }
            }
            _ => {
                return Err(invalid(
                    "Give SchemaVersionId, or SchemaId with SchemaVersionNumber.",
                ))
            }
        };
        let number = number.ok_or_else(|| missing("Schema version"))?;
        let v = self.get(
            ctx,
            SCHEMA_VERSION,
            &format!("{id}/{number:010}"),
            "Schema version",
        )?;
        Ok((id, v))
    }

    fn schema_view(&self, ctx: &RequestContext, id: &str, s: &Value) -> Value {
        let latest = self
            .schema_versions(ctx, id)
            .last()
            .and_then(|v| v["VersionNumber"].as_u64())
            .unwrap_or(0);
        let mut out = s.clone();
        out["LatestSchemaVersion"] = json!(latest);
        out["NextSchemaVersion"] = json!(s["Next"].as_u64().unwrap_or(1));
        if let Some(o) = out.as_object_mut() {
            o.remove("Next");
        }
        out
    }

    fn delete_schema(&self, ctx: &RequestContext, id: &str) {
        for v in self.schema_versions(ctx, id) {
            self.delete(ctx, VERSION_ID, text(&v, "SchemaVersionId"));
        }
        self.delete_under(ctx, SCHEMA_VERSION, &format!("{id}/"));
        self.delete(ctx, SCHEMA, id);
        self.delete(ctx, crate::TAGS, &Self::arn(ctx, &format!("schema/{id}")));
    }

    fn create_schema(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let registry = self.registry_of(ctx, body)?;
        if registry == DEFAULT_REGISTRY && self.registry(ctx, &registry).is_err() {
            self.new_registry(ctx, &registry, &Value::Null, &Value::Null)?;
        }
        self.registry(ctx, &registry)?;
        let name = registry_name(body, "SchemaName")?;
        let format = text(body, "DataFormat");
        let mode = match text(body, "Compatibility") {
            "" => "BACKWARD",
            m => m,
        };
        if !matches!(format, "AVRO" | "JSON") {
            return Err(invalid(
                "MCLE supports the AVRO and JSON data formats only.",
            ));
        }
        check_mode(format, mode)?;
        let definition = text(body, "SchemaDefinition");
        if definition.is_empty() {
            return Err(invalid("SchemaDefinition is required."));
        }
        validate(format, definition)
            .map_err(|e| invalid(format!("Schema definition is not valid: {e}")))?;
        let id = format!("{registry}/{name}");
        let now = self.stamp();
        let mut schema = json!({
            "RegistryName": registry, "RegistryArn": Self::arn(ctx, &format!("registry/{registry}")),
            "SchemaName": name, "SchemaArn": Self::arn(ctx, &format!("schema/{id}")),
            "DataFormat": format, "Compatibility": mode, "SchemaCheckpoint": 1,
            "SchemaStatus": "AVAILABLE", "CreatedTime": now, "UpdatedTime": now, "Next": 2,
        });
        if !body["Description"].is_null() {
            schema["Description"] = body["Description"].clone();
        }
        self.insert(ctx, SCHEMA, &id, &schema, &format!("Schema {name}"))?;
        self.add_tags(ctx, text(&schema, "SchemaArn"), &body["Tags"])?;
        let version = self.add_version(ctx, &id, &schema, definition, 1)?;
        let mut out = self.schema_view(ctx, &id, &schema);
        out["SchemaVersionId"] = version["SchemaVersionId"].clone();
        out["SchemaVersionStatus"] = version["Status"].clone();
        out["Tags"] = json!(self.tags(ctx, text(&schema, "SchemaArn")));
        Ok(out)
    }

    fn register_version(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let id = Self::schema_id(ctx, body)?;
        let mut schema = self.schema(ctx, &id)?;
        let definition = text(body, "SchemaDefinition");
        validate(text(&schema, "DataFormat"), definition)
            .map_err(|e| invalid(format!("Schema definition is not valid: {e}")))?;
        let wanted = canonical(definition);
        let found = self.schema_versions(ctx, &id).into_iter().find(|v| {
            v["Status"] == "AVAILABLE" && canonical(text(v, "SchemaDefinition")) == wanted
        });
        let version = match found {
            Some(v) => v,
            None => {
                if schema["Compatibility"] == "DISABLED" {
                    return Err(invalid(
                        "Compatibility is DISABLED: no more versions can be registered.",
                    ));
                }
                let n = schema["Next"].as_u64().unwrap_or(1);
                let version = self.add_version(ctx, &id, &schema, definition, n)?;
                schema["Next"] = json!(n + 1);
                schema["UpdatedTime"] = json!(self.stamp());
                self.put(&ctx.sandbox, &key(ctx, SCHEMA, &id), &schema)?;
                version
            }
        };
        Ok(json!({
            "SchemaVersionId": version["SchemaVersionId"],
            "VersionNumber": version["VersionNumber"], "Status": version["Status"],
        }))
    }

    fn new_registry(
        &self,
        ctx: &RequestContext,
        name: &str,
        description: &Value,
        tags: &Value,
    ) -> Result<Value, CloudError> {
        let arn = Self::arn(ctx, &format!("registry/{name}"));
        let now = self.stamp();
        let mut r = json!({
            "RegistryName": name, "RegistryArn": arn, "Status": "AVAILABLE",
            "CreatedTime": now, "UpdatedTime": now,
        });
        if !description.is_null() {
            r["Description"] = description.clone();
        }
        self.insert(ctx, REGISTRY, name, &r, &format!("Registry {name}"))?;
        self.add_tags(ctx, &arn, tags)?;
        r["Tags"] = json!(self.tags(ctx, &arn));
        Ok(r)
    }

    fn version_numbers(spec: &str) -> Result<Vec<u64>, CloudError> {
        let bad = || invalid("Versions is a number or a range such as 3-5.");
        let number = |s: &str| s.trim().parse::<u64>().map_err(|_| bad());
        let (low, high) = match spec.split_once('-') {
            Some((a, b)) => (number(a)?, number(b)?),
            None => (number(spec)?, number(spec)?),
        };
        if low == 0 || low > high || high - low >= 25 {
            return Err(bad());
        }
        Ok((low..=high).collect())
    }

    fn version_metadata(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let (id, mut version) = self.schema_version(ctx, body)?;
        let mut entries = version["Metadata"].as_array().cloned().unwrap_or_default();
        if op == "QuerySchemaVersionMetadata" {
            let wanted = body["MetadataList"].as_array();
            let mut map = serde_json::Map::new();
            // Newest value first; the older ones of a key follow it.
            for e in entries.iter().rev() {
                let k = text(e, "MetadataKey");
                let v = text(e, "MetadataValue");
                if !wanted.is_none_or(|w| {
                    w.iter()
                        .any(|x| text(x, "MetadataKey") == k && text(x, "MetadataValue") == v)
                }) {
                    continue;
                }
                let value = json!({"MetadataValue": v, "CreatedTime": e["CreatedTime"]});
                match map.get_mut(k) {
                    None => {
                        map.insert(k.to_string(), value);
                    }
                    Some(first) => {
                        let mut others = first["OtherMetadataValueList"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        others.push(value);
                        first["OtherMetadataValueList"] = json!(others);
                    }
                }
            }
            return Ok(json!({
                "MetadataInfoMap": map, "SchemaVersionId": version["SchemaVersionId"],
            }));
        }
        let pair = &body["MetadataKeyValue"];
        let (k, v) = (text(pair, "MetadataKey"), text(pair, "MetadataValue"));
        if k.is_empty() || v.is_empty() {
            return Err(invalid("MetadataKey and MetadataValue are required."));
        }
        let at = entries
            .iter()
            .position(|e| e["MetadataKey"] == k && e["MetadataValue"] == v);
        if op == "PutSchemaVersionMetadata" {
            if at.is_some() {
                return Err(exists("Metadata"));
            }
            if entries.len() >= 10 {
                return Err(CloudError::invalid("Too many metadata entries.")
                    .with_code("ResourceNumberLimitExceededException"));
            }
            entries
                .push(json!({"MetadataKey": k, "MetadataValue": v, "CreatedTime": self.stamp()}));
        } else {
            entries.remove(at.ok_or_else(|| missing("Metadata"))?);
        }
        version["Metadata"] = json!(entries);
        self.save_version(ctx, &id, &version)?;
        let schema = self.schema(ctx, &id)?;
        let latest = self
            .schema_versions(ctx, &id)
            .last()
            .is_some_and(|l| l["VersionNumber"] == version["VersionNumber"]);
        Ok(json!({
            "SchemaArn": schema["SchemaArn"], "SchemaName": schema["SchemaName"],
            "RegistryName": schema["RegistryName"], "LatestVersion": latest,
            "VersionNumber": version["VersionNumber"],
            "SchemaVersionId": version["SchemaVersionId"],
            "MetadataKey": k, "MetadataValue": v,
        }))
    }

    pub(crate) fn schema_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateRegistry" => {
                let name = registry_name(body, "RegistryName")?;
                self.new_registry(ctx, &name, &body["Description"], &body["Tags"])
            }
            "GetRegistry" => self.registry(ctx, &self.registry_of(ctx, body)?),
            "ListRegistries" => page(body, "Registries", self.values(ctx, REGISTRY, "")),
            "UpdateRegistry" => {
                let name = self.registry_of(ctx, body)?;
                let mut r = self.registry(ctx, &name)?;
                r["Description"] = body["Description"].clone();
                r["UpdatedTime"] = json!(self.stamp());
                self.put(&ctx.sandbox, &key(ctx, REGISTRY, &name), &r)?;
                Ok(json!({"RegistryName": name, "RegistryArn": r["RegistryArn"]}))
            }
            "DeleteRegistry" => {
                let name = self.registry_of(ctx, body)?;
                let r = self.registry(ctx, &name)?;
                for (id, _) in self.all(ctx, SCHEMA, &format!("{name}/")) {
                    self.delete_schema(ctx, &id);
                }
                self.delete(ctx, REGISTRY, &name);
                self.delete(
                    ctx,
                    crate::TAGS,
                    &Self::arn(ctx, &format!("registry/{name}")),
                );
                Ok(json!({
                    "RegistryName": name, "RegistryArn": r["RegistryArn"], "Status": "DELETING",
                }))
            }
            "CreateSchema" => self.create_schema(ctx, body),
            "GetSchema" => {
                let id = Self::schema_id(ctx, body)?;
                let s = self.schema(ctx, &id)?;
                Ok(self.schema_view(ctx, &id, &s))
            }
            "ListSchemas" => {
                let prefix = if body["RegistryId"].is_null() {
                    String::new()
                } else {
                    let name = self.registry_of(ctx, body)?;
                    self.registry(ctx, &name)?;
                    format!("{name}/")
                };
                let list = self
                    .values(ctx, SCHEMA, &prefix)
                    .into_iter()
                    .map(|s| {
                        json!({
                            "RegistryName": s["RegistryName"], "SchemaName": s["SchemaName"],
                            "SchemaArn": s["SchemaArn"], "Description": s["Description"],
                            "SchemaStatus": s["SchemaStatus"], "CreatedTime": s["CreatedTime"],
                            "UpdatedTime": s["UpdatedTime"],
                        })
                    })
                    .collect();
                page(body, "Schemas", list)
            }
            "UpdateSchema" => {
                let id = Self::schema_id(ctx, body)?;
                let mut s = self.schema(ctx, &id)?;
                let checkpoint = &body["SchemaVersionNumber"];
                if let Some(mode) = body["Compatibility"].as_str() {
                    check_mode(text(&s, "DataFormat"), mode)?;
                    if checkpoint.is_null() {
                        return Err(invalid(
                            "SchemaVersionNumber is required to change compatibility.",
                        ));
                    }
                    s["Compatibility"] = json!(mode);
                }
                if !checkpoint.is_null() {
                    let (_, v) = self.schema_version(
                        ctx,
                        &json!({"SchemaId": body["SchemaId"], "SchemaVersionNumber": checkpoint}),
                    )?;
                    s["SchemaCheckpoint"] = v["VersionNumber"].clone();
                }
                if !body["Description"].is_null() {
                    s["Description"] = body["Description"].clone();
                }
                s["UpdatedTime"] = json!(self.stamp());
                self.put(&ctx.sandbox, &key(ctx, SCHEMA, &id), &s)?;
                Ok(json!({
                    "SchemaArn": s["SchemaArn"], "SchemaName": s["SchemaName"],
                    "RegistryName": s["RegistryName"],
                }))
            }
            "DeleteSchema" => {
                let id = Self::schema_id(ctx, body)?;
                let s = self.schema(ctx, &id)?;
                self.delete_schema(ctx, &id);
                Ok(json!({
                    "SchemaArn": s["SchemaArn"], "SchemaName": s["SchemaName"], "Status": "DELETING",
                }))
            }
            "RegisterSchemaVersion" => self.register_version(ctx, body),
            "GetSchemaVersion" => {
                let (_, mut v) = self.schema_version(ctx, body)?;
                if let Some(o) = v.as_object_mut() {
                    o.remove("Metadata");
                }
                Ok(v)
            }
            "GetSchemaByDefinition" => {
                let id = Self::schema_id(ctx, body)?;
                self.schema(ctx, &id)?;
                let wanted = canonical(text(body, "SchemaDefinition"));
                let v = self
                    .schema_versions(ctx, &id)
                    .into_iter()
                    .find(|v| canonical(text(v, "SchemaDefinition")) == wanted)
                    .ok_or_else(|| missing("Schema version"))?;
                Ok(json!({
                    "SchemaVersionId": v["SchemaVersionId"], "SchemaArn": v["SchemaArn"],
                    "DataFormat": v["DataFormat"], "Status": v["Status"],
                    "CreatedTime": v["CreatedTime"],
                }))
            }
            "ListSchemaVersions" => {
                let id = Self::schema_id(ctx, body)?;
                self.schema(ctx, &id)?;
                let list = self
                    .schema_versions(ctx, &id)
                    .into_iter()
                    .map(|v| {
                        json!({
                            "SchemaArn": v["SchemaArn"], "SchemaVersionId": v["SchemaVersionId"],
                            "VersionNumber": v["VersionNumber"], "Status": v["Status"],
                            "CreatedTime": v["CreatedTime"],
                        })
                    })
                    .collect();
                page(body, "Schemas", list)
            }
            "DeleteSchemaVersions" => {
                let id = Self::schema_id(ctx, body)?;
                let s = self.schema(ctx, &id)?;
                let mut errors = Vec::new();
                for n in Self::version_numbers(text(body, "Versions"))? {
                    let at = format!("{id}/{n:010}");
                    let found = self.get(ctx, SCHEMA_VERSION, &at, "Schema version");
                    let refusal = match &found {
                        Err(e) => Some((e.code.clone(), e.message.clone())),
                        Ok(_) if s["SchemaCheckpoint"] == n && s["Compatibility"] != "NONE" => {
                            Some((
                                "InvalidInputException".into(),
                                "The checkpoint version cannot be deleted.".to_string(),
                            ))
                        }
                        Ok(_) => None,
                    };
                    match (refusal, found) {
                        (Some((code, message)), _) => errors.push(json!({
                            "VersionNumber": n,
                            "ErrorDetails": {"ErrorCode": code, "ErrorMessage": message},
                        })),
                        (None, Ok(v)) => {
                            self.delete(ctx, VERSION_ID, text(&v, "SchemaVersionId"));
                            self.delete(ctx, SCHEMA_VERSION, &at);
                        }
                        (None, Err(_)) => {}
                    }
                }
                Ok(json!({ "SchemaVersionErrors": errors }))
            }
            "CheckSchemaVersionValidity" => {
                let format = text(body, "DataFormat");
                if !matches!(format, "AVRO" | "JSON") {
                    return Err(invalid(
                        "MCLE supports the AVRO and JSON data formats only.",
                    ));
                }
                Ok(match validate(format, text(body, "SchemaDefinition")) {
                    Ok(()) => json!({"Valid": true}),
                    Err(e) => json!({"Valid": false, "Error": e}),
                })
            }
            "PutSchemaVersionMetadata"
            | "RemoveSchemaVersionMetadata"
            | "QuerySchemaVersionMetadata" => self.version_metadata(ctx, op, body),
            name => Err(CloudError::not_implemented("glue", name)),
        }
    }
}
