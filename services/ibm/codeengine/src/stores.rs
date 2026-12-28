//! Config maps and secrets of a project, and the environment variables that refer to them.

use crate::{bad, strip, valid_name, CodeEngine, Req};
use mcle_cloud_ibm::records::{self, conflict, Kind};
use mcle_sdk::{CloudError, OpOutput, SandboxId, Store};
use serde_json::{json, Map, Value};

pub(crate) static CONFIG_MAP: Kind = Kind::new("codeengine.config_map", "Config map");
pub(crate) static SECRET: Kind = Kind::new("codeengine.secret", "Secret");

/// Each secret format with the keys it must hold.
const FORMATS: [(&str, &[&str]); 5] = [
    ("generic", &[]),
    ("ssh_auth", &["ssh_key"]),
    ("basic_auth", &["username", "password"]),
    ("tls", &["tls_cert", "tls_key"]),
    ("registry", &["username", "password", "server"]),
];

fn entries(data: &Value) -> Result<Map<String, Value>, CloudError> {
    let m = match data {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err(bad("data must be an object of strings")),
    };
    let key_ok = |k: &str| {
        !k.is_empty()
            && k.len() <= 253
            && k.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if m.len() > 100 || !m.iter().all(|(k, v)| key_ok(k) && v.is_string()) {
        return Err(bad(
            "data must hold at most 100 string values with valid keys",
        ));
    }
    Ok(m)
}

/// Replaces references to config maps and secrets in `run_env_variables` with their values.
pub(crate) fn inject(
    store: &Store<Value>,
    sb: &SandboxId,
    v: &mut Value,
) -> Result<(), CloudError> {
    let project = v["project_id"].as_str().unwrap_or_default().to_string();
    let Some(list) = v["run_env_variables"].as_array() else {
        return Ok(());
    };
    let mut out = Vec::new();
    for e in list {
        let kind = match e["type"].as_str() {
            Some("config_map_full_reference" | "config_map_key_reference") => &CONFIG_MAP,
            Some("secret_full_reference" | "secret_key_reference") => &SECRET,
            _ => {
                out.push(e.clone());
                continue;
            }
        };
        let name = e["reference"].as_str().unwrap_or_default();
        let found = store
            .get(sb, &format!("{}/{project}/{name}", kind.key))
            .ok_or_else(|| bad(format!("{} '{name}' does not exist", kind.noun)))?;
        let data = found["data"].as_object().cloned().unwrap_or_default();
        let literal =
            |name: String, value: &Value| json!({"type": "literal", "name": name, "value": value});
        if e["type"]
            .as_str()
            .is_some_and(|t| t.ends_with("_full_reference"))
        {
            let prefix = e["prefix"].as_str().unwrap_or_default();
            out.extend(data.iter().map(|(k, v)| literal(format!("{prefix}{k}"), v)));
        } else {
            let key = e["key"].as_str().unwrap_or_default();
            let value = data
                .get(key)
                .ok_or_else(|| bad(format!("{} '{name}' has no key '{key}'", kind.noun)))?;
            out.push(literal(
                e["name"].as_str().unwrap_or(key).to_string(),
                value,
            ));
        }
    }
    v["run_env_variables"] = Value::Array(out);
    Ok(())
}

impl CodeEngine {
    /// The five operations on a project's config maps or secrets.
    pub(crate) fn stored(
        &self,
        r: &Req,
        kind: &'static Kind,
        verb: &str,
    ) -> Result<OpOutput, CloudError> {
        let secret = kind.key == SECRET.key;
        let project = r.input.param("project_id").unwrap_or_default().to_string();
        self.project(r, &project)?;
        let param = r.input.param("name").unwrap_or_default();
        let key = |name: &str| format!("{project}/{name}");
        let body = &r.input.body;
        let collection = if secret { "secrets" } else { "config_maps" };
        let format = |current: Option<&str>| -> Result<String, CloudError> {
            let f = body["format"].as_str().or(current).unwrap_or("generic");
            let (_, required) = FORMATS
                .iter()
                .find(|(n, _)| *n == f)
                .ok_or_else(|| bad(format!("MCLE does not support secrets of format '{f}'")))?;
            let data = entries(&body["data"])?;
            if let Some(k) = required.iter().find(|k| !data.contains_key(**k)) {
                return Err(bad(format!("A {f} secret needs data.{k}")));
            }
            Ok(f.to_string())
        };
        let view = |v: &Value| {
            let mut out = OpOutput::json(strip(v));
            if let Some(t) = v["entity_tag"].as_str() {
                out = out.with_header("etag", t);
            }
            out
        };
        match verb {
            "create" => {
                let name = body["name"].as_str().unwrap_or_default();
                if !valid_name(name, 253) {
                    return Err(bad(
                        "name must be lowercase letters, digits or hyphens, starting with a letter",
                    ));
                }
                if self.records.find(r.ctx, kind, &key(name)).is_some() {
                    return Err(conflict(format!("{} {name} already exists", kind.noun))
                        .with_code("resource_already_exists"));
                }
                let mut v = json!({
                    "name": name, "id": self.records.uuid(), "project_id": project,
                    "region": r.region, "data": entries(&body["data"])?,
                    "resource_type": format!("{}_v2", &collection[..collection.len() - 1]),
                    "entity_tag": self.etag(), "created_at": self.records.now(),
                    "href": format!("{}/projects/{project}/{collection}/{name}", r.base()),
                });
                if secret {
                    v["format"] = json!(format(None)?);
                }
                self.records.create(r.ctx, kind, &key(name), v.clone())?;
                let mut out = view(&v);
                out.status = 201;
                Ok(out)
            }
            "list" => {
                let items: Vec<Value> = self
                    .records
                    .children(r.ctx, kind, "project_id", &project)
                    .iter()
                    .map(strip)
                    .collect();
                let mut page = Map::new();
                page.insert(collection.into(), json!(items));
                page.insert("limit".into(), json!(100));
                Ok(OpOutput::json(Value::Object(page)))
            }
            "get" => Ok(view(&self.records.get(r.ctx, kind, &key(param))?)),
            "replace" => {
                let mut v = self.records.get(r.ctx, kind, &key(param))?;
                let tag = r.input.header("if-match");
                if tag.is_some_and(|t| t != "*" && v["entity_tag"] != t) {
                    return Err(records::conflict("The entity tag does not match")
                        .with_code("precondition_failed")
                        .with_status(412));
                }
                if secret {
                    v["format"] = json!(format(v["format"].as_str())?);
                }
                v["data"] = json!(entries(&body["data"])?);
                v["entity_tag"] = json!(self.etag());
                self.records.put(r.ctx, kind, &key(param), &v)?;
                Ok(view(&v))
            }
            _ => {
                self.records.delete(r.ctx, kind, &key(param))?;
                Ok(OpOutput::empty(202))
            }
        }
    }
}
