//! Models and request validators of a REST API, and what a deployment takes of them.

use crate::{bad_request, conflict, items, not_found, patch, ApiGateway};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use patch::{members, Kind};
use serde_json::{json, Map, Value};

/// The JSON schema keywords request validation checks, and those that only describe.
const CHECKED: &[&str] = &[
    "type",
    "properties",
    "required",
    "items",
    "enum",
    "additionalProperties",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "$schema",
    "title",
    "description",
    "example",
    "default",
    "format",
];

/// The first keyword of `schema` that validation could not honour.
fn unchecked(schema: &Value) -> Option<String> {
    let o = schema.as_object()?;
    if let Some(k) = o.keys().find(|k| !CHECKED.contains(&k.as_str())) {
        return Some(k.clone());
    }
    let properties = o.get("properties").and_then(Value::as_object);
    properties
        .into_iter()
        .flat_map(Map::values)
        .chain(o.get("items"))
        .chain(o.get("additionalProperties"))
        .find_map(unchecked)
}

/// Every API starts with these two.
pub fn defaults(api: &mut Value) {
    for (id, name, description) in [
        ("empty0", "Empty", "This is a default empty schema model"),
        ("error0", "Error", "This is a default error schema model"),
    ] {
        let schema = json!({"$schema": "http://json-schema.org/draft-04/schema#",
            "title": format!("{name} Schema"), "type": "object"});
        api["models"][name] = json!({"id": id, "name": name, "description": description,
            "contentType": "application/json", "schema": schema.to_string()});
    }
}

/// Writes into each method of a deployment's resources what its validator checks, so that later
/// changes to a validator or model wait for the next deployment.
pub fn resolve(doc: &Value, resources: &mut Value) -> Result<(), CloudError> {
    for resource in resources.as_object_mut().into_iter().flatten().map(|r| r.1) {
        let methods = resource["resourceMethods"].as_object_mut();
        for method in methods.into_iter().flatten().map(|m| m.1) {
            let Some(id) = method["requestValidatorId"].as_str() else {
                continue;
            };
            let Some(validator) = doc["validators"].get(id) else {
                continue;
            };
            let mut schemas = Map::new();
            if validator["validateRequestBody"] == true {
                for (content, name) in method["requestModels"].as_object().into_iter().flatten() {
                    let name = name.as_str().unwrap_or_default();
                    let model = doc["models"]
                        .get(name)
                        .ok_or_else(|| bad_request(format!("Invalid model name {name}")))?;
                    let schema: Value =
                        serde_json::from_str(model["schema"].as_str().unwrap_or("{}"))
                            .map_err(|_| bad_request(format!("Model {name} is not valid JSON")))?;
                    if let Some(k) = unchecked(&schema) {
                        return Err(bad_request(format!(
                            "MCLE does not support validating the JSON schema keyword {k} of model {name}"
                        )));
                    }
                    schemas.insert(content.clone(), schema);
                }
            }
            method["validation"] = json!({
                "parameters": validator["validateRequestParameters"] == true,
                "schemas": schemas,
            });
        }
    }
    Ok(())
}

impl ApiGateway {
    pub(crate) fn model_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let name = input.param("modelName").unwrap_or_default().to_string();
        match op {
            "CreateModel" => {
                let mut b = members(&input.body);
                b.entry("schema").or_insert(json!(""));
                let name = b
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric()))
                    .ok_or_else(|| bad_request("Model name must be alphanumeric"))?
                    .to_string();
                if b.get("contentType").and_then(Value::as_str).is_none() {
                    return Err(bad_request("A content type is required"));
                }
                if doc["models"].get(&name).is_some() {
                    return Err(conflict("Model name already exists for this REST API"));
                }
                b.insert("id".into(), json!(self.id(6)));
                let v = Value::Object(b);
                doc["models"][&name] = v.clone();
                self.save(ctx, &doc);
                Ok(OpOutput::json_status(201, v))
            }
            "GetModels" => Ok(items(
                doc["models"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|m| m.1.clone())
                    .collect(),
            )),
            _ => {
                let mut v = doc["models"]
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| not_found("Model", &name))?;
                if input.query("flatten") == Some("true") {
                    return Err(bad_request("MCLE does not support flatten"));
                }
                match op {
                    "GetModel" => Ok(OpOutput::json(v)),
                    "UpdateModel" => {
                        patch::apply(
                            &mut v,
                            &input.body,
                            &[
                                ("description", "description", Kind::Text),
                                ("schema", "schema", Kind::Text),
                            ],
                        )?;
                        doc["models"][&name] = v.clone();
                        self.save(ctx, &doc);
                        Ok(OpOutput::json(v))
                    }
                    _ => {
                        let used = doc["resources"].as_object().is_some_and(|r| {
                            r.values().any(|r| {
                                r["resourceMethods"].as_object().is_some_and(|m| {
                                    m.values().any(|m| {
                                        m["requestModels"]
                                            .as_object()
                                            .is_some_and(|o| o.values().any(|n| n == &name))
                                    })
                                })
                            })
                        });
                        if used {
                            return Err(conflict(format!(
                                "Cannot delete model '{name}', is referenced in method request"
                            )));
                        }
                        if let Some(o) = doc["models"].as_object_mut() {
                            o.remove(&name);
                        }
                        self.save(ctx, &doc);
                        Ok(OpOutput::empty(202))
                    }
                }
            }
        }
    }

    pub(crate) fn validator_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let mut doc = self.load(ctx, input.param("restApiId").unwrap_or_default())?;
        let id = input
            .param("requestValidatorId")
            .unwrap_or_default()
            .to_string();
        match op {
            "CreateRequestValidator" => {
                let mut b = members(&input.body);
                if b.get("name")
                    .and_then(Value::as_str)
                    .is_none_or(str::is_empty)
                {
                    return Err(bad_request("A name is required"));
                }
                b.entry("validateRequestBody").or_insert(json!(false));
                b.entry("validateRequestParameters").or_insert(json!(false));
                let new = self.id(6);
                b.insert("id".into(), json!(new));
                let v = Value::Object(b);
                doc["validators"][&new] = v.clone();
                self.save(ctx, &doc);
                Ok(OpOutput::json_status(201, v))
            }
            "GetRequestValidators" => Ok(items(
                doc["validators"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|m| m.1.clone())
                    .collect(),
            )),
            _ => {
                let mut v = doc["validators"]
                    .get(&id)
                    .cloned()
                    .ok_or_else(|| not_found("RequestValidator", &id))?;
                match op {
                    "GetRequestValidator" => Ok(OpOutput::json(v)),
                    "UpdateRequestValidator" => {
                        patch::apply(
                            &mut v,
                            &input.body,
                            &[
                                ("name", "name", Kind::Text),
                                ("validateRequestBody", "validateRequestBody", Kind::Bool),
                                (
                                    "validateRequestParameters",
                                    "validateRequestParameters",
                                    Kind::Bool,
                                ),
                            ],
                        )?;
                        doc["validators"][&id] = v.clone();
                        self.save(ctx, &doc);
                        Ok(OpOutput::json(v))
                    }
                    _ => {
                        if let Some(o) = doc["validators"].as_object_mut() {
                            o.remove(&id);
                        }
                        self.save(ctx, &doc);
                        Ok(OpOutput::empty(202))
                    }
                }
            }
        }
    }
}
