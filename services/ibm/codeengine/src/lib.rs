#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extras;
mod functions;
mod stores;
mod workloads;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_pubsub::relay;
use mcle_sdk::inspect::InspectedInvocation;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static PROJECT: Kind = Kind::new("codeengine.project", "Project");
static APP: Kind = Kind::new("codeengine.app", "App");
static JOB: Kind = Kind::new("codeengine.job", "Job");

/// A field and the value it takes when a request leaves it out.
pub(crate) type Fill = (&'static str, fn() -> Value);

const RUN_DEFAULTS: [Fill; 5] = [
    ("run_as_user", || json!(0)),
    ("run_service_account", || json!("default")),
    ("scale_cpu_limit", || json!("1")),
    ("scale_memory_limit", || json!("4G")),
    ("scale_ephemeral_storage_limit", || json!("400M")),
];

const APP_DEFAULTS: [Fill; 9] = [
    ("image_port", || json!(8080)),
    ("managed_domain_mappings", || json!("local_public")),
    ("scale_concurrency", || json!(100)),
    ("scale_concurrency_target", || json!(100)),
    ("scale_down_delay", || json!(0)),
    ("scale_initial_instances", || json!(1)),
    ("scale_max_instances", || json!(10)),
    ("scale_min_instances", || json!(0)),
    ("scale_request_timeout", || json!(300)),
];

const JOB_DEFAULTS: [Fill; 4] = [
    ("run_mode", || json!("task")),
    ("scale_array_spec", || json!("0")),
    ("scale_max_execution_time", || json!(7200)),
    ("scale_retry_limit", || json!(3)),
];

pub struct CodeEngine {
    records: Records,
    host: Host,
}

struct Facade(Arc<CodeEngine>);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let engine = Arc::new(CodeEngine {
        records: Records::new(host),
        host: host.clone(),
    });
    // Event Notifications posts to function URLs through the bus, which belongs to the host
    // the engine holds, so the engine is held weakly.
    let handler = Arc::downgrade(&engine);
    relay::on(
        host,
        "codeengine",
        "ibm:codeengine:Invoke",
        move |ctx, message| match handler.upgrade() {
            Some(engine) => engine.invoke_detached(ctx, message),
            None => Ok(()),
        },
    );
    Arc::new(Facade(engine))
}

pub(crate) fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("bad_request")
}

/// Kubernetes-style names: lowercase letters, digits and `-`, starting with a letter.
pub(crate) fn valid_name(n: &str, max: usize) -> bool {
    !n.is_empty()
        && n.len() <= max
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && !n.ends_with('-')
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn strip(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    v
}

pub(crate) fn with_etag(v: &Value) -> OpOutput {
    let mut out = OpOutput::json(strip(v));
    if let Some(t) = v["entity_tag"].as_str() {
        out.headers.push(("etag".into(), t.into()));
    }
    out
}

pub(crate) struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    region: String,
}

impl Req<'_> {
    pub(crate) fn base(&self) -> String {
        format!("https://api.{}.codeengine.cloud.ibm.com/v2", self.region)
    }
}

/// An app or job: its record kind, collection path and `resource_type`.
struct Workload {
    kind: &'static Kind,
    path: &'static str,
    rtype: &'static str,
    defaults: &'static [Fill],
}

static APPS: Workload = Workload {
    kind: &APP,
    path: "apps",
    rtype: "app_v2",
    defaults: &APP_DEFAULTS,
};
static FUNCS: Workload = Workload {
    kind: &functions::FUNCTION,
    path: "functions",
    rtype: "function_v2",
    defaults: &[],
};
static JOBS: Workload = Workload {
    kind: &JOB,
    path: "jobs",
    rtype: "job_v2",
    defaults: &JOB_DEFAULTS,
};

impl CodeEngine {
    fn project(&self, r: &Req, id: &str) -> Result<Value, CloudError> {
        self.records
            .find(r.ctx, &PROJECT, id)
            .filter(|p| p["region"] == r.region.as_str())
            .ok_or_else(|| not_found("Project", id))
    }

    fn create_project(&self, r: &Req) -> Result<OpOutput, CloudError> {
        let body = &r.input.body;
        let name = body["name"]
            .as_str()
            .filter(|n| !n.is_empty() && n.len() <= 128)
            .ok_or_else(|| bad("name is required"))?;
        let (account, _, _) = records::scope(r.ctx);
        if self
            .records
            .all(r.ctx, &PROJECT)
            .iter()
            .any(|p| p["name"] == name && p["region"] == r.region.as_str())
        {
            return Err(conflict(format!(
                "A project named {name} already exists in {}",
                r.region
            ))
            .with_code("project_name_already_exists"));
        }
        let id = self.records.uuid();
        let p = json!({
            "id": id, "name": name, "account_id": account, "region": r.region,
            "crn": records::crn(r.ctx, "codeengine", &r.region, "", "project", &id),
            "href": format!("{}/projects/{id}", r.base()), "resource_type": "project_v2",
            "status": "active", "created_at": self.records.now(),
        });
        let mut p = p;
        if let Some(rg) = body["resource_group_id"].as_str() {
            p["resource_group_id"] = json!(rg);
        }
        self.records.create(r.ctx, &PROJECT, &id, p.clone())?;
        Ok(OpOutput::json_status(202, p))
    }

    fn delete_project(&self, r: &Req, id: &str) -> Result<OpOutput, CloudError> {
        self.project(r, id)?;
        for k in [&stores::CONFIG_MAP, &stores::SECRET] {
            for x in self.records.children(r.ctx, k, "project_id", id) {
                let name = x["name"].as_str().unwrap_or_default();
                self.records.delete(r.ctx, k, &format!("{id}/{name}"))?;
            }
        }
        for w in [&APPS, &JOBS, &FUNCS] {
            for x in self.records.children(r.ctx, w.kind, "project_id", id) {
                self.records.delete(
                    r.ctx,
                    w.kind,
                    &format!("{id}/{}", x["name"].as_str().unwrap_or_default()),
                )?;
            }
        }
        for k in extras::kinds() {
            for x in self.records.children(r.ctx, k, "project_id", id) {
                let name = if std::ptr::eq(k, &extras::BINDING) {
                    &x["id"]
                } else {
                    &x["name"]
                };
                let key = format!("{id}/{}", name.as_str().unwrap_or_default());
                self.records.delete(r.ctx, k, &key)?;
            }
        }
        self.records.delete(r.ctx, &PROJECT, id)?;
        Ok(OpOutput::empty(202))
    }

    pub(crate) fn etag(&self) -> String {
        self.records.uuid().replace('-', "")[..16].to_string()
    }

    fn create(&self, r: &Req, w: &Workload, project: &Value) -> Result<OpOutput, CloudError> {
        let body = r.input.body.as_object().cloned().unwrap_or_default();
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if !valid_name(&name, 63) {
            return Err(bad(
                "name must be 1-63 lowercase letters, digits or hyphens, starting with a letter",
            ));
        }
        if body
            .get("image_reference")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            return Err(bad("image_reference is required"));
        }
        let pid = project["id"].as_str().unwrap_or_default();
        let id = self.records.uuid();
        let mut v = body;
        for (k, d) in RUN_DEFAULTS.iter().chain(w.defaults) {
            if v.get(*k).is_none_or(Value::is_null) {
                v.insert((*k).into(), d());
            }
        }
        let short = &pid[..12];
        v.insert("id".into(), json!(id));
        v.insert("project_id".into(), json!(pid));
        v.insert("region".into(), json!(r.region));
        v.insert("resource_type".into(), json!(w.rtype));
        v.insert("created_at".into(), json!(self.records.now()));
        v.insert("entity_tag".into(), json!(self.etag()));
        v.insert(
            "href".into(),
            json!(format!("{}/projects/{pid}/{}/{name}", r.base(), w.path)),
        );
        if std::ptr::eq(w, &APPS) {
            let port = v["image_port"].clone();
            if let Some(p) = v
                .get_mut("probe_readiness")
                .filter(|p| p.get("port").is_none() && p["type"] == "tcp")
            {
                p["port"] = port;
            }
            v.insert(
                "endpoint".into(),
                json!(format!(
                    "https://{name}.{short}.{}.codeengine.appdomain.cloud",
                    r.region
                )),
            );
            v.insert(
                "endpoint_internal".into(),
                json!(format!("http://{name}.{short}.svc.cluster.local")),
            );
            v.insert("status".into(), json!("ready"));
            v.insert(
                "status_details".into(),
                json!({"latest_created_revision": format!("{name}-00001"),
                "latest_ready_revision": format!("{name}-00001"), "reason": "ready"}),
            );
            v.insert("computed_env_variables".into(), json!([
                {"type": "literal", "name": "CE_API_BASE_URL", "value": format!("https://api.{}.codeengine.cloud.ibm.com", r.region)},
                {"type": "literal", "name": "CE_APP", "value": name},
                {"type": "literal", "name": "CE_DOMAIN", "value": format!("{}.codeengine.appdomain.cloud", r.region)},
                {"type": "literal", "name": "CE_PROJECT_ID", "value": short},
                {"type": "literal", "name": "CE_REGION", "value": r.region},
                {"type": "literal", "name": "CE_SUBDOMAIN", "value": short},
            ]));
        } else {
            v.insert(
                "computed_env_variables".into(),
                json!([
                    {"type": "literal", "name": "CE_JOB", "value": name},
                    {"type": "literal", "name": "CE_PROJECT_ID", "value": short},
                    {"type": "literal", "name": "CE_REGION", "value": r.region},
                ]),
            );
        }
        let v = Value::Object(v);
        if std::ptr::eq(w, &APPS) {
            self.check_app(r.ctx, &v)?;
        }
        let key = format!("{pid}/{name}");
        if self.records.find(r.ctx, w.kind, &key).is_some() {
            return Err(conflict(format!("{} {name} already exists", w.kind.noun))
                .with_code("resource_already_exists"));
        }
        self.records.create(r.ctx, w.kind, &key, v.clone())?;
        let mut out = with_etag(&v);
        out.status = if std::ptr::eq(w, &APPS) { 202 } else { 201 };
        Ok(out)
    }

    fn update(&self, r: &Req, w: &Workload, key: &str) -> Result<OpOutput, CloudError> {
        let cur = self.records.get(r.ctx, w.kind, key)?;
        let want = r
            .input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("if-match"))
            .map(|(_, v)| v.as_str());
        if want.is_some_and(|t| t != "*" && cur["entity_tag"] != t) {
            return Err(conflict("The entity tag does not match")
                .with_code("precondition_failed")
                .with_status(412));
        }
        let mut patch: Map<String, Value> = r.input.body.as_object().cloned().unwrap_or_default();
        for k in [
            "id",
            "name",
            "project_id",
            "region",
            "resource_type",
            "created_at",
            "href",
            "entity_tag",
            "endpoint",
            "endpoint_internal",
            "status",
        ] {
            patch.remove(k);
        }
        if std::ptr::eq(w, &APPS) {
            let mut merged = cur.clone();
            records::merge(&mut merged, &Value::Object(patch.clone()));
            self.check_app(r.ctx, &merged)?;
        }
        let tag = self.etag();
        let (v, ()) = self.records.modify(r.ctx, w.kind, key, |x| {
            for (k, val) in patch {
                if val.is_null() {
                    if let Some(m) = x.as_object_mut() {
                        m.remove(&k);
                    }
                } else {
                    x[k.as_str()] = val;
                }
            }
            x["entity_tag"] = json!(tag);
            if x["resource_type"] == "app_v2" {
                let n = x["name"].as_str().unwrap_or_default().to_string();
                let rev = x["status_details"]["latest_created_revision"]
                    .as_str()
                    .and_then(|s| s.rsplit('-').next())
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(1)
                    + 1;
                x["status_details"]["latest_created_revision"] = json!(format!("{n}-{rev:05}"));
                x["status_details"]["latest_ready_revision"] = json!(format!("{n}-{rev:05}"));
            }
            Ok(())
        })?;
        Ok(with_etag(&v))
    }

    fn workload(&self, r: &Req, w: &Workload, verb: &str) -> Result<OpOutput, CloudError> {
        let project = self.project(r, r.input.param("project_id").unwrap_or_default())?;
        let pid = project["id"].as_str().unwrap_or_default();
        let key = format!("{pid}/{}", r.input.param("name").unwrap_or_default());
        match verb {
            "create" if std::ptr::eq(w, &FUNCS) => self.create_function(r, &project),
            "create" => self.create(r, w, &project),
            "list" => {
                let items: Vec<Value> = self
                    .records
                    .children(r.ctx, w.kind, "project_id", pid)
                    .iter()
                    .map(strip)
                    .collect();
                Ok(OpOutput::json(json!({w.path: items, "limit": 50})))
            }
            "get" => Ok(with_etag(&self.records.get(r.ctx, w.kind, &key)?)),
            "update" => {
                self.evict(r.ctx, &key);
                self.update(r, w, &key)
            }
            _ => {
                self.evict(r.ctx, &key);
                self.records.delete(r.ctx, w.kind, &key)?;
                Ok(OpOutput::empty(202))
            }
        }
    }

    fn handle(&self, r: &Req, op: &str) -> Result<OpOutput, CloudError> {
        let id = r.input.param("id").unwrap_or_default().to_string();
        match op {
            "create_project" => self.create_project(r),
            "list_projects" => {
                let items: Vec<Value> = self
                    .records
                    .all(r.ctx, &PROJECT)
                    .into_iter()
                    .filter(|p| p["region"] == r.region.as_str())
                    .collect();
                Ok(OpOutput::json(json!({"projects": items, "limit": 100})))
            }
            "get_project" => Ok(OpOutput::json(self.project(r, &id)?)),
            "delete_project" => self.delete_project(r, &id),
            "create_config_map" => self.stored(r, &stores::CONFIG_MAP, "create"),
            "list_config_maps" => self.stored(r, &stores::CONFIG_MAP, "list"),
            "get_config_map" => self.stored(r, &stores::CONFIG_MAP, "get"),
            "replace_config_map" => self.stored(r, &stores::CONFIG_MAP, "replace"),
            "delete_config_map" => self.stored(r, &stores::CONFIG_MAP, "delete"),
            "create_secret" => self.stored(r, &stores::SECRET, "create"),
            "list_secrets" => self.stored(r, &stores::SECRET, "list"),
            "get_secret" => self.stored(r, &stores::SECRET, "get"),
            "replace_secret" => self.stored(r, &stores::SECRET, "replace"),
            "delete_secret" => self.stored(r, &stores::SECRET, "delete"),
            "list_function_runtimes" => Ok(functions::runtimes()),
            "create_build" => self.extra(r, "builds", "create"),
            "list_builds" => self.extra(r, "builds", "list"),
            "get_build" => self.extra(r, "builds", "get"),
            "update_build" => self.extra(r, "builds", "update"),
            "delete_build" => self.extra(r, "builds", "delete"),
            "create_build_run" => self.extra(r, "build_runs", "create"),
            "list_build_runs" => self.extra(r, "build_runs", "list"),
            "get_build_run" => self.extra(r, "build_runs", "get"),
            "delete_build_run" => self.extra(r, "build_runs", "delete"),
            "create_binding" => self.extra(r, "bindings", "create"),
            "list_bindings" => self.extra(r, "bindings", "list"),
            "get_binding" => self.extra(r, "bindings", "get"),
            "delete_binding" => self.extra(r, "bindings", "delete"),
            "create_domain_mapping" => self.extra(r, "domain_mappings", "create"),
            "list_domain_mappings" => self.extra(r, "domain_mappings", "list"),
            "get_domain_mapping" => self.extra(r, "domain_mappings", "get"),
            "update_domain_mapping" => self.extra(r, "domain_mappings", "update"),
            "delete_domain_mapping" => self.extra(r, "domain_mappings", "delete"),
            "create_persistent_data_store" => self.extra(r, "persistent_data_stores", "create"),
            "list_persistent_data_stores" => self.extra(r, "persistent_data_stores", "list"),
            "get_persistent_data_store" => self.extra(r, "persistent_data_stores", "get"),
            "delete_persistent_data_store" => self.extra(r, "persistent_data_stores", "delete"),
            "create_allowed_outbound_destination" => {
                self.extra(r, "allowed_outbound_destinations", "create")
            }
            "list_allowed_outbound_destinations" => {
                self.extra(r, "allowed_outbound_destinations", "list")
            }
            "get_allowed_outbound_destination" => {
                self.extra(r, "allowed_outbound_destinations", "get")
            }
            "update_allowed_outbound_destination" => {
                self.extra(r, "allowed_outbound_destinations", "update")
            }
            "delete_allowed_outbound_destination" => {
                self.extra(r, "allowed_outbound_destinations", "delete")
            }
            _ => {
                let (verb, noun) = op.split_once('_').unwrap_or((op, ""));
                let w = if noun.starts_with("app") {
                    &APPS
                } else if noun.starts_with("function") {
                    &FUNCS
                } else {
                    &JOBS
                };
                self.workload(r, w, verb)
            }
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Facade {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self.0.as_ref())
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(self.0.clone().resume(sandboxes.to_vec()));
        }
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
        let host = input
            .header("host")
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let engine = &self.0;
        if host.ends_with(".codeengine.appdomain.cloud") {
            if let Some(out) = engine.serve_app(ctx, &input, &host).await {
                return Ok(out);
            }
            return engine.invoke(ctx, &input, &host).await;
        }
        if meta.name.starts_with("invoke_function") {
            return Err(CloudError::not_implemented("ibm", &input.path));
        }
        let r = Req {
            ctx,
            region: records::region(ctx, &input),
            input: &input,
        };
        if meta.name.ends_with("job_run") || meta.name.ends_with("job_runs") {
            return engine.job_runs(&r, meta.name, &input).await;
        }
        // What is about to change or go, to start or stop what runs for it.
        let project = input.param("project_id").or(input.param("id"));
        let project = project.unwrap_or_default().to_string();
        let name = match meta.name {
            "create_app" => input.body["name"].as_str().unwrap_or_default(),
            _ => input.param("name").unwrap_or_default(),
        };
        let key = format!("{project}/{name}");
        let gone: Vec<(String, Value)> = match meta.name {
            "delete_app" => engine
                .records
                .find(ctx, &APP, &key)
                .map(|v| (key.clone(), v))
                .into_iter()
                .collect(),
            "delete_project" => engine
                .records
                .children(ctx, &APP, "project_id", &project)
                .into_iter()
                .filter_map(|v| Some((format!("{project}/{}", v["name"].as_str()?), v)))
                .collect(),
            _ => Vec::new(),
        };
        match meta.name {
            "delete_job" => {
                engine.records.get(ctx, &JOB, &key)?;
                engine.remove_runs(&r, &project, Some(name)).await;
            }
            "delete_project" => {
                engine.project(&r, &project)?;
                engine.remove_runs(&r, &project, None).await;
            }
            _ => {}
        }
        let out = {
            // One change at a time: a handler reads records, changes them and writes them back.
            static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _turn = TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            engine.handle(&r, meta.name)?
        };
        for (key, v) in gone {
            engine.remove_app(&ctx.sandbox, &key, &v).await;
        }
        if matches!(meta.name, "create_app" | "update_app") {
            engine.apply_app(&ctx.sandbox, &key).await?;
        }
        Ok(out)
    }
}

impl CodeEngine {
    pub(crate) fn origin(&self, sb: &SandboxId) -> mcle_runtime::Origin {
        mcle_runtime::Origin {
            sandbox: sb.clone(),
            cloud: CloudId::IBM,
            service: "codeengine",
            time: self.host.clock.now(),
        }
    }
}

impl Inspector for CodeEngine {
    fn invocations(&self, sb: &SandboxId) -> Vec<(String, InspectedInvocation)> {
        mcle_runtime::Functions::of(&self.host)
            .history(&CloudId::IBM, "codeengine", sb)
            .into_iter()
            .map(|i| {
                (
                    i.function
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    i,
                )
            })
            .collect()
    }

    fn forget(&self, sb: Option<&SandboxId>) {
        mcle_runtime::Functions::of(&self.host).forget_history(&CloudId::IBM, "codeengine", sb);
    }
}
