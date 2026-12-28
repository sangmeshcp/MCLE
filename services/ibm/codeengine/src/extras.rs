//! Builds, build runs, service bindings, domain mappings, persistent data stores and allowed
//! outbound destinations. All are records of a project; bindings also add environment variables
//! to the workload they name.

use crate::{bad, stores, strip, valid_name, CodeEngine, Req};
use mcle_cloud_ibm::records::{self, conflict, Kind};
use mcle_sdk::{CloudError, OpOutput, SandboxId, Store};
use serde_json::{json, Map, Value};

static BUILD: Kind = Kind::new("codeengine.build", "Build");
static BUILD_RUN: Kind = Kind::new("codeengine.build_run", "Build run");
pub(crate) static BINDING: Kind = Kind::new("codeengine.binding", "Binding");
static MAPPING: Kind = Kind::new("codeengine.domain_mapping", "Domain mapping");
static DATA_STORE: Kind = Kind::new("codeengine.data_store", "Persistent data store");
static DESTINATION: Kind = Kind::new("codeengine.outbound", "Allowed outbound destination");

/// A project's collection: its path segment, `resource_type` and record kind. Bindings are
/// addressed by id, everything else by name.
struct Collection {
    path: &'static str,
    rtype: &'static str,
    kind: &'static Kind,
}

static COLLECTIONS: [Collection; 6] = [
    Collection {
        path: "builds",
        rtype: "build_v2",
        kind: &BUILD,
    },
    Collection {
        path: "build_runs",
        rtype: "build_run_v2",
        kind: &BUILD_RUN,
    },
    Collection {
        path: "bindings",
        rtype: "binding_v2",
        kind: &BINDING,
    },
    Collection {
        path: "domain_mappings",
        rtype: "domain_mapping_v2",
        kind: &MAPPING,
    },
    Collection {
        path: "persistent_data_stores",
        rtype: "persistent_data_store_v2",
        kind: &DATA_STORE,
    },
    Collection {
        path: "allowed_outbound_destinations",
        rtype: "allowed_outbound_destination_v2",
        kind: &DESTINATION,
    },
];

const NO_BUILDS: &str = "MCLE does not build container images: no build was run and no image \
                         was pushed. Deploy an image that exists, or build it with your own tools.";

/// The kinds holding a project's records, for project deletion.
pub(crate) fn kinds() -> impl Iterator<Item = &'static Kind> {
    COLLECTIONS.iter().map(|c| c.kind)
}

/// Environment variables the bindings of the workload `v` add.
pub(crate) fn bound_variables(store: &Store<Value>, sb: &SandboxId, v: &Value) -> Vec<Value> {
    let project = v["project_id"].as_str().unwrap_or_default();
    let mut out = Vec::new();
    for (_, b) in store.list(sb, &format!("{}/{project}/", BINDING.key)) {
        if b["component"]["name"] != v["name"]
            || b["component"]["resource_type"] != v["resource_type"]
        {
            continue;
        }
        let secret = b["secret_name"].as_str().unwrap_or_default();
        let Some(secret) = store.get(sb, &format!("{}/{project}/{secret}", stores::SECRET.key))
        else {
            continue;
        };
        let prefix = b["prefix"].as_str().unwrap_or_default();
        for (k, x) in stores::values(&secret) {
            out.push(json!({"type": "literal",
                "name": format!("{prefix}_{}", k.to_ascii_uppercase()), "value": x}));
        }
    }
    out
}

impl CodeEngine {
    fn secret_exists(&self, r: &Req, project: &str, name: &str) -> Result<Value, CloudError> {
        self.records
            .find(r.ctx, &stores::SECRET, &format!("{project}/{name}"))
            .ok_or_else(|| bad(format!("Secret '{name}' does not exist")))
    }

    /// Checks a record's fields and fills its defaults.
    fn check(
        &self,
        r: &Req,
        c: &Collection,
        project: &str,
        v: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        let has = |v: &Map<String, Value>, k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        };
        let need = |v: &Map<String, Value>, k: &str| match has(v, k) {
            true => Ok(()),
            false => Err(bad(format!("{k} is required"))),
        };
        match c.path {
            "builds" => {
                need(v, "output_image")?;
                need(v, "output_secret")?;
                need(v, "strategy_type")?;
                let secret = v["output_secret"].as_str().unwrap_or_default().to_string();
                self.secret_exists(r, project, &secret)?;
                let strategy = v["strategy_type"].as_str().unwrap_or_default();
                if !matches!(strategy, "dockerfile" | "buildpacks") {
                    return Err(bad("strategy_type must be dockerfile or buildpacks"));
                }
                v.entry("source_type").or_insert(json!("git"));
                if v["source_type"] == "git" {
                    need(v, "source_url")?;
                }
                v.entry("strategy_size").or_insert(json!("medium"));
                v.entry("strategy_spec_file").or_insert(json!("Dockerfile"));
                v.entry("timeout").or_insert(json!(600));
                v.entry("run_build_params").or_insert(json!([]));
                v.insert("status".into(), json!("ready"));
                v.insert("status_details".into(), json!({"reason": "registered"}));
            }
            "build_runs" => {
                if let Some(b) = v.get("build_name").and_then(Value::as_str) {
                    let build = self.records.get(r.ctx, &BUILD, &format!("{project}/{b}"))?;
                    for k in [
                        "output_image",
                        "output_secret",
                        "source_type",
                        "source_url",
                        "source_revision",
                        "strategy_type",
                        "strategy_size",
                        "strategy_spec_file",
                        "timeout",
                        "run_build_params",
                    ] {
                        if let Some(x) = build.get(k) {
                            v.entry(k).or_insert(x.clone());
                        }
                    }
                } else {
                    need(v, "output_image")?;
                    need(v, "strategy_type")?;
                    v.entry("build_name").or_insert(json!(""));
                    v.entry("source_type").or_insert(json!("git"));
                    v.entry("strategy_size").or_insert(json!("medium"));
                    v.entry("run_build_params").or_insert(json!([]));
                }
                v.entry("service_account").or_insert(json!("default"));
                v.insert("status".into(), json!("failed"));
                v.insert(
                    "status_details".into(),
                    json!({"reason": "failed", "output_message": NO_BUILDS}),
                );
            }
            "bindings" => {
                need(v, "prefix")?;
                need(v, "secret_name")?;
                let secret = v["secret_name"].as_str().unwrap_or_default().to_string();
                let secret = self.secret_exists(r, project, &secret)?;
                if secret["format"] != "service_access" {
                    return Err(bad("A binding needs a secret of format service_access"));
                }
                self.component(r, project, v.get("component"))?;
                v.insert("status".into(), json!("ready"));
            }
            "domain_mappings" => {
                need(v, "tls_secret")?;
                let secret = v["tls_secret"].as_str().unwrap_or_default().to_string();
                if self.secret_exists(r, project, &secret)?["format"] != "tls" {
                    return Err(bad("tls_secret must name a secret of format tls"));
                }
                self.component(r, project, v.get("component"))?;
                v.insert("status".into(), json!("ready"));
                v.insert("user_managed".into(), json!(true));
                v.insert("status_details".into(), json!({"reason": "ready"}));
                v.insert("visibility".into(), json!("public"));
                v.insert(
                    "cname_target".into(),
                    json!(format!(
                        "custom.{project}.{}.codeengine.appdomain.cloud",
                        r.region
                    )),
                );
            }
            "persistent_data_stores" => {
                need(v, "storage_type")?;
                if v["storage_type"] != "object_storage" {
                    return Err(bad("storage_type must be object_storage"));
                }
                let data = v.get("data").cloned().unwrap_or_default();
                for k in ["bucket_name", "bucket_location", "secret_name"] {
                    if data[k].as_str().is_none_or(str::is_empty) {
                        return Err(bad(format!("data.{k} is required")));
                    }
                }
                let secret = data["secret_name"].as_str().unwrap_or_default();
                self.secret_exists(r, project, secret)?;
            }
            _ => {
                if v.get("type").and_then(Value::as_str) != Some("cidr_block") {
                    return Err(CloudError::not_implemented(
                        "codeengine",
                        "outbound destinations other than cidr_block",
                    ));
                }
                let block = v.get("cidr_block").and_then(Value::as_str);
                let valid = block.and_then(|b| b.split_once('/')).is_some_and(|(a, n)| {
                    a.parse::<std::net::Ipv4Addr>().is_ok()
                        && n.parse::<u8>().is_ok_and(|n| n <= 32)
                });
                if !valid {
                    return Err(bad("cidr_block must be an IPv4 block"));
                }
                v.insert("status".into(), json!("ready"));
            }
        }
        Ok(())
    }

    /// `{name, resource_type}` must name an app, job or function of the project.
    fn component(&self, r: &Req, project: &str, c: Option<&Value>) -> Result<(), CloudError> {
        let c = c.ok_or_else(|| bad("component is required"))?;
        let kind = match c["resource_type"].as_str() {
            Some("app_v2") => &crate::APP,
            Some("job_v2") => &crate::JOB,
            Some("function_v2") => &crate::functions::FUNCTION,
            _ => {
                return Err(bad(
                    "component.resource_type must be app_v2, job_v2 or function_v2",
                ))
            }
        };
        let name = c["name"].as_str().unwrap_or_default();
        self.records
            .find(r.ctx, kind, &format!("{project}/{name}"))
            .map(|_| ())
            .ok_or_else(|| bad(format!("{} '{name}' does not exist", kind.noun)))
    }

    pub(crate) fn extra(&self, r: &Req, path: &str, verb: &str) -> Result<OpOutput, CloudError> {
        let c = COLLECTIONS
            .iter()
            .find(|c| c.path == path)
            .ok_or_else(|| CloudError::not_implemented("codeengine", path))?;
        let project = r.input.param("project_id").unwrap_or_default().to_string();
        self.project(r, &project)?;
        let param = r
            .input
            .param("name")
            .or(r.input.param("id"))
            .unwrap_or_default();
        let key = |n: &str| format!("{project}/{n}");
        let view = |v: &Value| {
            let mut out = OpOutput::json(strip(v));
            if let Some(t) = v["entity_tag"].as_str() {
                out = out.with_header("etag", t);
            }
            out
        };
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        match verb {
            "create" => {
                let mut v = body;
                let id = self.records.uuid();
                let name = match v.get("name").and_then(Value::as_str) {
                    Some(n) => n.to_string(),
                    None if c.path == "bindings" => id.clone(),
                    None if c.path == "build_runs" => format!(
                        "{}-run-{}",
                        v.get("build_name")
                            .and_then(Value::as_str)
                            .unwrap_or("build"),
                        &id[..6]
                    ),
                    None => String::new(),
                };
                let fqdn = c.path == "domain_mappings";
                if fqdn && !(name.contains('.') && name.len() <= 253) {
                    return Err(bad("name must be a fully qualified domain name"));
                }
                if !fqdn && c.path != "bindings" && !valid_name(&name, 63) {
                    return Err(bad(
                        "name must be 1-63 lowercase letters, digits or hyphens, starting with a letter",
                    ));
                }
                let slot = if c.path == "bindings" { &id } else { &name };
                if self.records.find(r.ctx, c.kind, &key(slot)).is_some() {
                    return Err(conflict(format!("{} {name} already exists", c.kind.noun))
                        .with_code("resource_already_exists"));
                }
                self.check(r, c, &project, &mut v)?;
                if c.path != "bindings" {
                    v.insert("name".into(), json!(name));
                }
                for (k, x) in [
                    ("id", json!(id)),
                    ("project_id", json!(project)),
                    ("region", json!(r.region)),
                    ("resource_type", json!(c.rtype)),
                    ("entity_tag", json!(self.etag())),
                    ("created_at", json!(self.records.now())),
                    (
                        "href",
                        json!(format!("{}/projects/{project}/{}/{slot}", r.base(), c.path)),
                    ),
                ] {
                    v.insert(k.into(), x);
                }
                let v = Value::Object(v);
                self.records.create(r.ctx, c.kind, &key(slot), v.clone())?;
                let mut out = view(&v);
                out.status = if c.path == "build_runs" { 202 } else { 201 };
                Ok(out)
            }
            "list" => {
                let build = r.input.query("build_name");
                let items: Vec<Value> = self
                    .records
                    .children(r.ctx, c.kind, "project_id", &project)
                    .iter()
                    .filter(|v| build.is_none_or(|b| v["build_name"] == b))
                    .map(strip)
                    .collect();
                let mut page = Map::new();
                page.insert(c.path.into(), json!(items));
                page.insert("limit".into(), json!(100));
                Ok(OpOutput::json(Value::Object(page)))
            }
            "get" => Ok(view(&self.records.get(r.ctx, c.kind, &key(param))?)),
            "update" => {
                let current = self.records.get(r.ctx, c.kind, &key(param))?;
                let tag = r.input.header("if-match");
                if tag.is_some_and(|t| t != "*" && current["entity_tag"] != t) {
                    return Err(records::conflict("The entity tag does not match")
                        .with_code("precondition_failed")
                        .with_status(412));
                }
                let mut v = current.as_object().cloned().unwrap_or_default();
                for (k, x) in body {
                    if !matches!(k.as_str(), "name" | "id" | "project_id" | "href") {
                        v.insert(k, x);
                    }
                }
                self.check(r, c, &project, &mut v)?;
                v.insert("entity_tag".into(), json!(self.etag()));
                let v = Value::Object(v);
                self.records.put(r.ctx, c.kind, &key(param), &v)?;
                Ok(view(&v))
            }
            _ => {
                self.records.delete(r.ctx, c.kind, &key(param))?;
                Ok(OpOutput::empty(202))
            }
        }
    }
}
