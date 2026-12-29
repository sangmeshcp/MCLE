#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;
mod workloads;

use mcle_cloud_oci::ocid::{self, Kind, Ocids, WORK_REQUEST};
use mcle_engine_compute::{Compute, ComputeEngine, Observer, Restart};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

static INSTANCE: Kind = Kind::new(
    "ContainerInstance",
    "ContainerInstances",
    "containerInstanceId",
    "computecontainerinstance",
    "ACTIVE",
);
static CONTAINER: Kind = Kind::new(
    "Container",
    "Containers",
    "containerId",
    "computecontainer",
    "ACTIVE",
);
/// Log lines kept per container.
const KEPT: usize = 2000;

type Logs = Arc<Mutex<HashMap<String, VecDeque<String>>>>;

pub struct ContainerInstances {
    ocids: Ocids,
    host: Host,
    logs: Logs,
}

struct Facade(Arc<ContainerInstances>);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Facade(Arc::new(ContainerInstances {
        ocids: Ocids::new(host),
        host: host.clone(),
        logs: Logs::default(),
    })))
}

/// Keeps what the containers of one instance print.
struct Keep {
    logs: Logs,
    /// Container name to OCID.
    ids: HashMap<String, String>,
}

#[async_trait::async_trait]
impl Observer for Keep {
    async fn log(&self, _instance: &str, container: &str, lines: Vec<String>) {
        let Some(id) = self.ids.get(container) else {
            return;
        };
        let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
        let kept = logs.entry(id.clone()).or_default();
        kept.extend(lines);
        let over = kept.len().saturating_sub(KEPT);
        kept.drain(..over);
    }
}

fn workload(id: &str) -> String {
    format!("oci-containerinstance/{id}")
}

impl ContainerInstances {
    /// Runs what a stored instance asks for.
    async fn start(&self, sb: &SandboxId, v: &Value) -> Result<(), CloudError> {
        let ids = v["containers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some((
                    c["displayName"].as_str()?.to_string(),
                    c["containerId"].as_str()?.to_string(),
                ))
            })
            .collect();
        let mut spec = workloads::spec(sb, &v["_request"])?;
        spec.observer = Some(Arc::new(Keep {
            logs: self.logs.clone(),
            ids,
        }));
        let id = v["id"].as_str().unwrap_or_default();
        let compute = Compute::of(&self.host);
        match spec.restart {
            Restart::Always => compute.apply(sb, &workload(id), spec).await,
            _ => compute.run_job(sb, &workload(id), spec).await.map(drop),
        }
    }

    /// The instance as it stands now.
    fn view(&self, sb: &SandboxId, mut v: Value) -> Value {
        let id = v["id"].as_str().unwrap_or_default().to_string();
        if v["lifecycleState"] != "INACTIVE" {
            v["lifecycleState"] = json!(match Compute::of(&self.host).status(sb, &workload(&id)) {
                Some(s) if s.finished() && s.failed > 0 => "FAILED",
                Some(s) if s.finished() => "INACTIVE",
                Some(s) if s.running > 0 => "ACTIVE",
                _ => "CREATING",
            });
            if let Some(why) = Compute::of(&self.host)
                .status(sb, &workload(&id))
                .and_then(|s| s.failure)
            {
                v["lifecycleDetails"] = json!(why);
            }
        }
        if let Some(o) = v.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
        }
        v
    }

    fn container(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let mut c = self.ocids.get(ctx, &CONTAINER, id)?;
        let owner = c["containerInstanceId"].as_str().unwrap_or_default();
        let state = self.ocids.get(ctx, &INSTANCE, owner)?;
        let state = self.view(&ctx.sandbox, state)["lifecycleState"].clone();
        if let Some(s) = Compute::of(&self.host).status(&ctx.sandbox, &workload(owner)) {
            let name = c["displayName"].as_str().unwrap_or_default();
            if let Some(code) = s.instances.iter().rev().find_map(|i| {
                i.exit_codes
                    .iter()
                    .find(|(n, _)| n.as_str() == name)
                    .map(|(_, c)| *c)
            }) {
                c["exitCode"] = json!(code);
            }
        }
        c["lifecycleState"] = state;
        Ok(c)
    }

    async fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let request = &input.body;
        let compartment = request["compartmentId"]
            .as_str()
            .filter(|c| !c.is_empty())
            .ok_or_else(|| ocid::invalid("compartmentId is required"))?;
        for field in ["availabilityDomain", "shape"] {
            if request[field].as_str().is_none_or(str::is_empty) {
                return Err(ocid::invalid(format!("{field} is required")));
            }
        }
        if !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        let spec = workloads::spec(&ctx.sandbox, request)?;
        let id = self.ocids.new_ocid(ctx, INSTANCE.ocid);
        let mut containers = Vec::new();
        for (n, def) in spec.containers.iter().enumerate() {
            let mut c = Map::new();
            c.insert("compartmentId".into(), json!(compartment));
            c.insert("containerInstanceId".into(), json!(id));
            c.insert("displayName".into(), json!(def.name));
            c.insert(
                "imageUrl".into(),
                request["containers"][n]["imageUrl"].clone(),
            );
            c.insert(
                "availabilityDomain".into(),
                request["availabilityDomain"].clone(),
            );
            let c = self.ocids.create(ctx, &CONTAINER, c)?;
            containers.push(json!({"containerId": c["id"], "displayName": def.name}));
        }
        let mut body = Map::new();
        body.insert("id".into(), json!(id));
        for field in [
            "compartmentId",
            "availabilityDomain",
            "shape",
            "shapeConfig",
            "vnics",
            "freeformTags",
            "definedTags",
        ] {
            if !request[field].is_null() {
                body.insert(field.into(), request[field].clone());
            }
        }
        let name = request["displayName"].as_str().map_or_else(
            || format!("containerinstance-{}", &id[id.len() - 8..]),
            str::to_string,
        );
        body.insert("displayName".into(), json!(name));
        body.insert(
            "containerRestartPolicy".into(),
            json!(request["containerRestartPolicy"]
                .as_str()
                .unwrap_or("ALWAYS")),
        );
        body.insert("containerCount".into(), json!(containers.len()));
        body.insert("containers".into(), json!(containers));
        // What to run again after a restart of MCLE or an import; never returned.
        body.insert("_request".into(), request.clone());
        let v = self.ocids.create(ctx, &INSTANCE, body)?;
        self.start(&ctx.sandbox, &v).await?;
        let wr = self.ocids.work_request(ctx, &INSTANCE, "CREATED", &v)?;
        Ok(OpOutput::json(self.view(&ctx.sandbox, v)).with_header(WORK_REQUEST, wr))
    }

    async fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let id = input.param("containerInstanceId").unwrap_or_default();
        let compute = Compute::of(&self.host);
        match op {
            "CreateContainerInstance" => self.create(ctx, input).await,
            "ListContainerInstances" => {
                let items: Vec<Value> = self
                    .ocids
                    .list(ctx, &INSTANCE, input)
                    .into_iter()
                    .map(|v| self.view(sb, v))
                    .filter(|v| {
                        input
                            .query("lifecycleState")
                            .is_none_or(|s| v["lifecycleState"] == s)
                    })
                    .collect();
                Ok(OpOutput::json(json!({"items": items})))
            }
            "GetContainerInstance" => Ok(OpOutput::json(
                self.view(sb, self.ocids.get(ctx, &INSTANCE, id)?),
            )),
            "UpdateContainerInstance" => {
                let mut patch = Map::new();
                for field in ["displayName", "freeformTags", "definedTags"] {
                    patch.insert(field.into(), input.body[field].clone());
                }
                let v = self
                    .ocids
                    .update(ctx, &INSTANCE, id, &Value::Object(patch))?;
                let wr = self.ocids.work_request(ctx, &INSTANCE, "UPDATED", &v)?;
                Ok(OpOutput::json(self.view(sb, v)).with_header(WORK_REQUEST, wr))
            }
            "StartContainerInstance" | "StopContainerInstance" | "RestartContainerInstance" => {
                let mut v = self.ocids.get(ctx, &INSTANCE, id)?;
                if !op.starts_with("Start") {
                    compute.delete(sb, &workload(id)).await;
                }
                let state = if op.starts_with("Stop") {
                    v["lifecycleState"] = json!("INACTIVE");
                    "INACTIVE"
                } else {
                    if !compute.available() {
                        return Err(Compute::unavailable());
                    }
                    v["lifecycleState"] = json!("ACTIVE");
                    self.start(sb, &v).await?;
                    "ACTIVE"
                };
                // Only the state: tags may have changed while the workload did.
                let v = self
                    .ocids
                    .update(ctx, &INSTANCE, id, &json!({"lifecycleState": state}))?;
                let wr = self.ocids.work_request(ctx, &INSTANCE, "UPDATED", &v)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "DeleteContainerInstance" => {
                let v = self.ocids.delete(ctx, &INSTANCE, id)?;
                compute.delete(sb, &workload(id)).await;
                for c in v["containers"].as_array().into_iter().flatten() {
                    let cid = c["containerId"].as_str().unwrap_or_default();
                    let _ = self.ocids.delete(ctx, &CONTAINER, cid);
                    let mut logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
                    logs.remove(cid);
                }
                let wr = self.ocids.work_request(ctx, &INSTANCE, "DELETED", &v)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ChangeContainerInstanceCompartment" => {
                let target = input.body["compartmentId"].as_str().unwrap_or_default();
                if target.is_empty() {
                    return Err(ocid::invalid("compartmentId is required"));
                }
                let v = self.ocids.get(ctx, &INSTANCE, id)?;
                self.ocids.change_compartment(ctx, &INSTANCE, id, target)?;
                for c in v["containers"].as_array().into_iter().flatten() {
                    let cid = c["containerId"].as_str().unwrap_or_default();
                    self.ocids
                        .change_compartment(ctx, &CONTAINER, cid, target)?;
                }
                let v = self.ocids.get(ctx, &INSTANCE, id)?;
                let wr = self.ocids.work_request(ctx, &INSTANCE, "UPDATED", &v)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "UpdateContainer" => {
                let cid = input.param("containerId").unwrap_or_default();
                let mut patch = Map::new();
                for field in ["displayName", "freeformTags", "definedTags"] {
                    if !input.body[field].is_null() {
                        patch.insert(field.into(), input.body[field].clone());
                    }
                }
                let c = self
                    .ocids
                    .update(ctx, &CONTAINER, cid, &Value::Object(patch))?;
                let wr = self.ocids.work_request(ctx, &CONTAINER, "UPDATED", &c)?;
                Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
            }
            "ListContainerInstanceShapes" => Ok(OpOutput::json(json!({"items": [
                {"name": "CI.Standard.E4.Flex", "processorDescription": "AMD EPYC"},
                {"name": "CI.Standard.A1.Flex", "processorDescription": "Ampere Altra"},
            ]}))),
            "ListWorkRequests" => match input.query("compartmentId") {
                Some(c) => Ok(OpOutput::json(
                    json!({"items": self.ocids.work_requests(ctx, Some(c))}),
                )),
                None => Err(ocid::invalid("compartmentId is required")),
            },
            "ListContainers" => {
                let items: Vec<Value> = self
                    .ocids
                    .list(ctx, &CONTAINER, input)
                    .iter()
                    .filter_map(|c| self.container(ctx, c["id"].as_str()?).ok())
                    .collect();
                Ok(OpOutput::json(json!({"items": items})))
            }
            "GetContainer" => Ok(OpOutput::json(
                self.container(ctx, input.param("containerId").unwrap_or_default())?,
            )),
            "RetrieveLogs" => {
                let cid = input.param("containerId").unwrap_or_default();
                self.ocids.get(ctx, &CONTAINER, cid)?;
                let logs = self.logs.lock().unwrap_or_else(PoisonError::into_inner);
                let text: String = logs
                    .get(cid)
                    .into_iter()
                    .flatten()
                    .map(|l| format!("{l}\n"))
                    .collect();
                Ok(OpOutput {
                    status: 200,
                    headers: Vec::new(),
                    body: Body::Bytes {
                        content_type: "text/plain".into(),
                        data: text.into(),
                    },
                })
            }
            _ => self
                .ocids
                .serve_work_requests(ctx, op, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("containerinstances", op))),
        }
    }

    async fn resume(self: Arc<Self>, sandboxes: Vec<SandboxId>) {
        let engine = CrudEngine::new(&self.host);
        for sb in sandboxes {
            for r in engine.list(&sb, &format!("oci.{}", INSTANCE.ocid), "") {
                Compute::of(&self.host).delete(&sb, &workload(&r.id)).await;
                if r.body["lifecycleState"] == "INACTIVE" {
                    continue;
                }
                if let Err(e) = self.start(&sb, &r.body).await {
                    tracing::warn!(instance = %r.id, "container instance not resumed: {e}");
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.0.serve(ctx, meta.name, &input).await
    }
}
