#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod workloads;

use mcle_cloud_azure::shaper::arm_id;
use mcle_engine_compute::{Compute, ComputeEngine, Observer, Restart};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::invoke::{CallTarget, InternalCall};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CloudId, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, ResourceId, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

const GROUP: &str = "group";
/// Log lines kept per container.
const KEPT: usize = 2000;

type Logs = Arc<Mutex<HashMap<(String, String), VecDeque<String>>>>;

pub struct ContainerInstance {
    generic: GenericCrudFacade,
    host: Host,
    logs: Logs,
}

struct Facade(Arc<ContainerInstance>);

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Facade(Arc::new(ContainerInstance {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
        logs: Logs::default(),
    })))
}

/// Keeps what the containers of one group print.
struct Keep {
    logs: Logs,
    group: String,
}

#[async_trait::async_trait]
impl Observer for Keep {
    async fn log(&self, _instance: &str, container: &str, lines: Vec<String>) {
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = logs
            .entry((self.group.clone(), container.to_string()))
            .or_default();
        kept.extend(lines);
        let over = kept.len().saturating_sub(KEPT);
        kept.drain(..over);
    }
}

fn workload(key: &str) -> String {
    format!("containerinstance{key}")
}

fn last(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or_default()
}

fn missing(id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.ContainerInstance/containerGroups/{}' was not found.",
        last(id)
    ))
    .with_code("ResourceNotFound")
}

/// The hostname of a public group with a DNS label.
fn fqdn(body: &Value) -> Option<&str> {
    body["properties"]["ipAddress"]["fqdn"].as_str()
}

fn shape(body: &mut Value) {
    let location = body["location"].as_str().unwrap_or("eastus").to_string();
    let p = &mut body["properties"];
    if let Some(label) = p["ipAddress"]["dnsNameLabel"].as_str() {
        let host = format!("{label}.{location}.azurecontainer.io").to_ascii_lowercase();
        p["ipAddress"]["fqdn"] = json!(host);
        p["ipAddress"]["ip"] = json!("20.62.0.1");
    }
    p["provisioningState"] = json!("Succeeded");
}

/// Secure values are write-only.
fn redact(body: &mut Value) {
    let strip = |group: &mut Value| {
        for c in group["properties"]["containers"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            for kv in c["properties"]["environmentVariables"]
                .as_array_mut()
                .into_iter()
                .flatten()
            {
                if let Some(o) = kv.as_object_mut() {
                    o.remove("secureValue");
                }
            }
        }
    };
    match body["value"].as_array_mut() {
        Some(groups) => groups.iter_mut().for_each(strip),
        None => strip(body),
    }
}

impl ContainerInstance {
    /// Handing an identity to a group needs the right to assign it.
    async fn may_assign(&self, ctx: &RequestContext, body: &Value) -> Result<(), CloudError> {
        let identities = body["identity"]["userAssignedIdentities"].as_object();
        for id in identities.into_iter().flatten().map(|(id, _)| id) {
            self.host
                .invoker()?
                .call(InternalCall {
                    cloud: CloudId::AZURE,
                    target: CallTarget::Op {
                        service: "containerinstance".into(),
                        op: "McleCheckAssignIdentity".into(),
                        path_params: Vec::new(),
                    },
                    sandbox: ctx.sandbox.clone(),
                    principal: ctx.principal.clone(),
                    scope: ctx.scope.clone(),
                    query: Vec::new(),
                    headers: Vec::new(),
                    body: json!({"identityId": id}),
                    raw: Default::default(),
                    origin: ResourceId::ArmId(id.clone()),
                    depth: 1,
                })
                .await?;
        }
        Ok(())
    }

    /// Starts a stored group's containers afresh.
    async fn start(&self, sb: &SandboxId, key: &str, body: &Value) -> Result<(), CloudError> {
        let compute = Compute::of(&self.host);
        compute.delete(sb, &workload(key)).await;
        let mut spec = workloads::spec(sb, &body["properties"])?;
        let port = spec.ingress_port;
        spec.observer = Some(Arc::new(Keep {
            logs: self.logs.clone(),
            group: format!("{}|{key}", sb.0),
        }));
        match spec.restart {
            Restart::Always => compute.apply(sb, &workload(key), spec).await?,
            _ => compute.run_job(sb, &workload(key), spec).await.map(drop)?,
        }
        if let (Some(host), Some(port)) = (fqdn(body), port) {
            compute.publish(sb, host, &workload(key), port);
        }
        Ok(())
    }

    async fn stop(&self, sb: &SandboxId, key: &str, body: &Value) {
        let compute = Compute::of(&self.host);
        if let Some(host) = fqdn(body) {
            compute.unpublish(sb, host);
        }
        compute.delete(sb, &workload(key)).await;
    }

    /// The group as it stands now.
    fn view(&self, sb: &SandboxId, mut body: Value) -> Value {
        let Some(id) = body["id"].as_str().map(str::to_ascii_lowercase) else {
            return body;
        };
        let compute = Compute::of(&self.host);
        if compute.available() {
            let state = match compute.status(sb, &workload(&id)) {
                _ if body["properties"]["instanceView"]["state"] == "Stopped" => "Stopped",
                Some(s) if s.finished() && s.failed > 0 => "Failed",
                Some(s) if s.finished() => "Succeeded",
                Some(s) if s.running > 0 => "Running",
                Some(_) => "Pending",
                None => "Stopped",
            };
            body["properties"]["instanceView"] = json!({"state": state});
        }
        redact(&mut body);
        body
    }

    async fn custom(
        &self,
        ctx: &RequestContext,
        op: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let engine = self.generic.engine();
        // `.../containerGroups/{name}/{action}` or `.../{name}/containers/{container}/logs`.
        let (group, container) = match op {
            "Containers_ListLogs" => {
                let path = id.rsplit_once('/').map(|(a, _)| a).unwrap_or_default();
                let (group, container) = path.rsplit_once('/').unwrap_or_default();
                let group = group.rsplit_once('/').map(|(a, _)| a).unwrap_or_default();
                (group, container)
            }
            _ => (id.rsplit_once('/').map(|(a, _)| a).unwrap_or_default(), ""),
        };
        let key = group.to_ascii_lowercase();
        let rec = engine.get(sb, GROUP, &key).ok_or_else(|| missing(group))?;
        let compute = Compute::of(&self.host);
        if op == "Containers_ListLogs" {
            let known = rec.body["properties"]["containers"]
                .as_array()
                .is_some_and(|c| c.iter().any(|c| c["name"] == container));
            if !known {
                return Err(missing(container));
            }
            let logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
            let tail = input.query("tail").and_then(|t| t.parse::<usize>().ok());
            let lines = logs.get(&(format!("{}|{key}", sb.0), container.to_string()));
            let lines: Vec<&String> = lines.into_iter().flatten().collect();
            let from = lines.len().saturating_sub(tail.unwrap_or(usize::MAX));
            let content: String = lines[from..].iter().map(|l| format!("{l}\n")).collect();
            return Ok(OpOutput::json(json!({"content": content})));
        }
        let mut body = rec.body.clone();
        if op.ends_with("_Stop") {
            self.stop(sb, &key, &body).await;
            body["properties"]["instanceView"] = json!({"state": "Stopped"});
        } else {
            if !compute.available() {
                return Err(Compute::unavailable());
            }
            body["properties"]["instanceView"] = Value::Null;
            self.start(sb, &key, &body).await?;
        }
        engine.replace(sb, rec, body)?;
        Ok(OpOutput::empty(204))
    }

    /// A request to a group's own hostname.
    async fn invoke(&self, ctx: &RequestContext, input: &OpInput) -> OpOutput {
        let host = input.header("host").unwrap_or_default();
        let host = host.split(':').next().unwrap_or_default();
        let compute = Compute::of(&self.host);
        match compute.published(&ctx.sandbox, host) {
            Some((key, port)) => {
                let path = input.path.split('?').next().unwrap_or_default();
                compute
                    .serve(&ctx.sandbox, &key, Some(port), input, path)
                    .await
            }
            None => OpOutput::json_status(
                404,
                json!({"error": {"code": "NotFound", "message": "No group answers here."}}),
            ),
        }
    }

    async fn resume(self: Arc<Self>, sandboxes: Vec<SandboxId>) {
        for sb in sandboxes {
            for rec in self.generic.engine().list(&sb, GROUP, "") {
                let key = rec.id.to_ascii_lowercase();
                if rec.body["properties"]["instanceView"]["state"] == "Stopped" {
                    self.stop(&sb, &key, &rec.body).await;
                } else if let Err(e) = self.start(&sb, &key, &rec.body).await {
                    tracing::warn!(group = %rec.id, "container group not resumed: {e}");
                }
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

    fn restored(&self, sandboxes: &[SandboxId]) {
        if !Compute::of(&self.0.host).available() {
            return;
        }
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
        let groups = &self.0;
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.starts_with("invoke.") {
            return Ok(groups.invoke(ctx, &input).await);
        }
        // The gateway has judged the caller; answering is all there is to it.
        if meta.name == "McleCheckAssignIdentity" {
            return Ok(OpOutput::json(json!({})));
        }
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            return groups.custom(ctx, meta.name, &id, &input).await;
        };
        let sb = &ctx.sandbox;
        let engine = groups.generic.engine();
        let compute = Compute::of(&groups.host);
        let key = id.to_ascii_lowercase();
        let existing = engine.get(sb, GROUP, &key);
        match binding.verb {
            CrudVerb::Delete if existing.is_none() => return Ok(OpOutput::empty(204)),
            CrudVerb::Upsert => {
                if input.body["location"].as_str().is_none_or(str::is_empty) {
                    return Err(CloudError::invalid("The location property is required.")
                        .with_code("LocationRequired"));
                }
                // Refused before anything is stored.
                if compute.available() {
                    workloads::spec(sb, &input.body["properties"])?;
                    groups.may_assign(ctx, &input.body).await?;
                } else {
                    return Err(Compute::unavailable());
                }
            }
            CrudVerb::Update => {
                // Only tags change on a group that exists.
                if input.body["properties"].is_object() {
                    return Err(CloudError::invalid("An update changes tags only.")
                        .with_code("InvalidRequestContent"));
                }
            }
            _ => {}
        }
        let mut out = groups.generic.serve(ctx, meta, input).await?;
        match binding.verb {
            CrudVerb::Upsert => {
                if let Some(old) = &existing {
                    groups.stop(sb, &key, &old.body).await;
                }
                if let Some(rec) = engine.get(sb, GROUP, &key) {
                    let mut body = rec.body.clone();
                    shape(&mut body);
                    let stored = engine.replace(sb, rec, body)?.body;
                    groups.start(sb, &key, &stored).await?;
                    out.body = Body::Json(groups.view(sb, stored));
                }
            }
            CrudVerb::Delete => {
                if let Some(old) = existing {
                    groups.stop(sb, &key, &old.body).await;
                    let mut logs = groups.logs.lock().unwrap_or_else(PoisonError::into_inner);
                    let group = format!("{}|{key}", sb.0);
                    logs.retain(|(g, _), _| *g != group);
                }
            }
            CrudVerb::Read | CrudVerb::Update => {
                if let Body::Json(b) = &mut out.body {
                    *b = groups.view(sb, b.take());
                }
            }
            _ => {
                if let Body::Json(b) = &mut out.body {
                    redact(b);
                }
            }
        }
        Ok(out)
    }
}
