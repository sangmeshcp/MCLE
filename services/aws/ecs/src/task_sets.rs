//! Task sets of services with an `EXTERNAL` deployment controller. Each runs its share of the
//! service's desired count as a workload of its own, named `<service>~<task set>`.

use crate::tasks::{error, short, text, Place};
use crate::Ecs;
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};

const TASK_SETS: &str = "ecs_task_sets";

fn missing() -> CloudError {
    error("TaskSetNotFoundException", "Task set not found.")
}

fn percent(scale: &Value) -> Result<f64, CloudError> {
    if scale["unit"].as_str().is_some_and(|u| u != "PERCENT") {
        return Err(error(
            "InvalidParameterException",
            "The scale unit is PERCENT.",
        ));
    }
    scale["value"]
        .as_f64()
        .filter(|v| (0.0..=100.0).contains(v))
        .ok_or_else(|| {
            error(
                "InvalidParameterException",
                "The scale value is from 0 to 100.",
            )
        })
}

/// The task count of `scale` percent of `desired`, rounded up.
fn share(desired: u64, scale: f64) -> u64 {
    (desired as f64 * scale / 100.0).ceil() as u64
}

impl Ecs {
    pub(crate) fn task_sets(&self, place: &Place, cluster: &str, service: &str) -> Vec<Value> {
        let prefix = place.key(cluster, &format!("{service}~"));
        let mut sets: Vec<Value> = self
            .host
            .state
            .list(TASK_SETS, &place.sb, &prefix)
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        sets.sort_by(|a, b| {
            let at = |t: &Value| t["created"].as_f64().unwrap_or(0.0);
            at(a).total_cmp(&at(b))
        });
        sets
    }

    /// The records the workloads of every task set of a cluster were applied from.
    pub(crate) fn task_set_workloads(&self, place: &Place, cluster: &str) -> Vec<Value> {
        self.host
            .state
            .list(TASK_SETS, &place.sb, &place.key(cluster, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    /// The workload name that holds the task `id` of a service.
    pub(crate) fn holding(&self, place: &Place, cluster: &str, service: &str, id: &str) -> String {
        let compute = Compute::of(&self.host);
        self.task_sets(place, cluster, service)
            .iter()
            .map(|t| text(&t["name"]))
            .find(|name| {
                compute
                    .status(&place.sb, &place.service_workload(cluster, name))
                    .is_some_and(|s| s.instances.iter().any(|i| i.id == id))
            })
            .unwrap_or_else(|| service.to_string())
    }

    pub(crate) fn task_set_view(&self, place: &Place, t: &Value) -> Value {
        let cluster = text(&t["cluster"]);
        let (service, id) = (text(&t["service"]), text(&t["id"]));
        let status = Compute::of(&self.host)
            .status(
                &place.sb,
                &place.service_workload(&cluster, &text(&t["name"])),
            )
            .unwrap_or_default();
        let desired = t["desired"].as_u64().unwrap_or(0);
        let steady = u64::from(status.running) == desired && status.pending == 0;
        let mut out = json!({
            "id": id,
            "taskSetArn": place.arn(&format!("task-set/{cluster}/{service}/{id}")),
            "serviceArn": place.arn(&format!("service/{cluster}/{service}")),
            "clusterArn": place.arn(&format!("cluster/{cluster}")),
            "status": t["status"], "taskDefinition": t["definition"],
            "computedDesiredCount": desired, "runningCount": status.running,
            "pendingCount": status.pending, "scale": {"value": t["scale"], "unit": "PERCENT"},
            "stabilityStatus": if steady { "STEADY_STATE" } else { "STABILIZING" },
            "launchType": t["launchType"].as_str().unwrap_or("FARGATE"),
            "createdAt": t["created"], "updatedAt": t["updated"],
            "startedBy": format!("ecs-svc/{id}"),
            "loadBalancers": t.get("loadBalancers").filter(|v| !v.is_null()).cloned()
                .unwrap_or_else(|| json!([])),
            "serviceRegistries": [],
        });
        for k in ["externalId", "networkConfiguration", "tags"] {
            if !t[k].is_null() {
                out[k] = t[k].clone();
            }
        }
        out
    }

    /// Brings every task set of a service to its share of the desired count.
    pub(crate) async fn scale_task_sets(
        &self,
        place: &Place,
        service: &Value,
    ) -> Result<(), CloudError> {
        let cluster = text(&service["cluster"]);
        let desired = service["desired"].as_u64().unwrap_or(0);
        for mut t in self.task_sets(place, &cluster, &text(&service["name"])) {
            t["desired"] = json!(share(desired, t["scale"].as_f64().unwrap_or(0.0)));
            t["updated"] = self.epoch();
            self.apply_task_set(place, &t).await?;
        }
        Ok(())
    }

    async fn apply_task_set(&self, place: &Place, t: &Value) -> Result<(), CloudError> {
        let compute = Compute::of(&self.host);
        if compute.available() {
            self.apply_service(place, t).await?;
        } else if t["desired"].as_u64().unwrap_or(0) > 0 {
            return Err(Compute::unavailable());
        }
        let key = place.key(&text(&t["cluster"]), &text(&t["name"]));
        self.host.state.put(TASK_SETS, &place.sb, &key, t.clone());
        Ok(())
    }

    pub(crate) async fn drop_task_sets(&self, place: &Place, cluster: &str, service: &str) {
        for t in self.task_sets(place, cluster, service) {
            let name = text(&t["name"]);
            Compute::of(&self.host)
                .delete(&place.sb, &place.service_workload(cluster, &name))
                .await;
            self.host
                .state
                .delete(TASK_SETS, &place.sb, &place.key(cluster, &name));
        }
    }

    pub(crate) async fn resume_task_sets(&self, sb: &SandboxId) {
        for (key, t) in self.host.state.list(TASK_SETS, sb, "") {
            let place = Place {
                sb: sb.clone(),
                account: text(&t["account"]),
                region: text(&t["region"]),
            };
            let workload = place.service_workload(&text(&t["cluster"]), &text(&t["name"]));
            Compute::of(&self.host).delete(sb, &workload).await;
            if let Err(e) = self.apply_task_set(&place, &t).await {
                tracing::warn!(task_set = %key, "ECS task set not resumed: {e}");
            }
        }
    }

    pub(crate) async fn task_set_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        let name = short(b["service"].as_str().unwrap_or_default()).to_string();
        let mut service = self
            .host
            .state
            .get(
                crate::tasks::SERVICES,
                &place.sb,
                &place.key(&cluster, &name),
            )
            .filter(|r| r["status"] == "ACTIVE")
            .ok_or_else(|| error("ServiceNotFoundException", "Service not found."))?;
        if service["controller"] != "EXTERNAL" {
            return Err(error(
                "InvalidParameterException",
                "Task sets belong to services with an EXTERNAL deployment controller.",
            ));
        }
        let sets = self.task_sets(&place, &cluster, &name);
        let named = |reference: &str| {
            let id = short(reference);
            sets.iter()
                .find(|t| t["id"] == id)
                .cloned()
                .ok_or_else(missing)
        };
        let out = match op {
            "CreateTaskSet" => {
                for k in ["capacityProviderStrategy", "serviceRegistries"] {
                    if b[k].as_array().is_some_and(|a| !a.is_empty()) {
                        return Err(error(
                            "InvalidParameterException",
                            format!("MCLE does not support {k} on a task set."),
                        ));
                    }
                }
                if let Some(token) = b["clientToken"].as_str() {
                    if let Some(t) = sets.iter().find(|t| t["token"] == token) {
                        return Ok(OpOutput::json(
                            json!({"taskSet": self.task_set_view(&place, t)}),
                        ));
                    }
                }
                let def = self
                    .resolve(ctx, b["taskDefinition"].as_str().unwrap_or_default())?
                    .body;
                self.check_pass(ctx, &def).await?;
                crate::spec::containers(&place.sb, &def, &Value::Null)?;
                let scale = match &b["scale"] {
                    Value::Null => 0.0,
                    s => percent(s)?,
                };
                let id = format!("ecs-svc-{}", self.host.ids.uuid().simple());
                let desired = share(service["desired"].as_u64().unwrap_or(0), scale);
                let t = json!({
                    "account": place.account, "region": place.region, "cluster": cluster,
                    "name": format!("{name}~{id}"), "service": name, "id": id,
                    "definition": def["taskDefinitionArn"], "desired": desired, "scale": scale,
                    "status": "ACTIVE", "deployment": id, "loadBalancers": b["loadBalancers"],
                    "networkConfiguration": b["networkConfiguration"],
                    "launchType": b["launchType"], "externalId": b["externalId"],
                    "tags": b["tags"], "token": b["clientToken"],
                    "created": self.epoch(), "updated": self.epoch(),
                });
                self.apply_task_set(&place, &t).await?;
                self.task_set_view(&place, &t)
            }
            "UpdateTaskSet" => {
                let mut t = named(b["taskSet"].as_str().unwrap_or_default())?;
                let scale = percent(&b["scale"])?;
                t["scale"] = json!(scale);
                t["desired"] = json!(share(service["desired"].as_u64().unwrap_or(0), scale));
                t["updated"] = self.epoch();
                self.apply_task_set(&place, &t).await?;
                self.task_set_view(&place, &t)
            }
            "UpdateServicePrimaryTaskSet" => {
                let chosen = named(b["primaryTaskSet"].as_str().unwrap_or_default())?;
                for mut t in sets.clone() {
                    t["status"] = json!(if t["id"] == chosen["id"] {
                        "PRIMARY"
                    } else {
                        "ACTIVE"
                    });
                    let key = place.key(&cluster, &text(&t["name"]));
                    self.host.state.put(TASK_SETS, &place.sb, &key, t);
                }
                service["definition"] = chosen["definition"].clone();
                service["updated"] = self.epoch();
                self.host.state.put(
                    crate::tasks::SERVICES,
                    &place.sb,
                    &place.key(&cluster, &name),
                    service,
                );
                let mut t = chosen;
                t["status"] = json!("PRIMARY");
                self.task_set_view(&place, &t)
            }
            "DeleteTaskSet" => {
                let t = named(b["taskSet"].as_str().unwrap_or_default())?;
                if t["desired"].as_u64().unwrap_or(0) > 0 && b["force"] != true {
                    return Err(error(
                        "InvalidParameterException",
                        "Scale the task set to 0 or set force.",
                    ));
                }
                let mut view = self.task_set_view(&place, &t);
                view["status"] = json!("DRAINING");
                let workload = text(&t["name"]);
                Compute::of(&self.host)
                    .delete(&place.sb, &place.service_workload(&cluster, &workload))
                    .await;
                self.host
                    .state
                    .delete(TASK_SETS, &place.sb, &place.key(&cluster, &workload));
                view
            }
            _ => {
                let wanted: Vec<&str> = b["taskSets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let mut found = Vec::new();
                let mut failures = Vec::new();
                if wanted.is_empty() {
                    found = sets.iter().map(|t| self.task_set_view(&place, t)).collect();
                } else {
                    for w in wanted {
                        match named(w) {
                            Ok(t) => found.push(self.task_set_view(&place, &t)),
                            Err(_) => failures.push(json!({"arn": w, "reason": "MISSING"})),
                        }
                    }
                }
                let tags = b["include"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "TAGS"));
                if !tags {
                    for t in &mut found {
                        if let Some(o) = t.as_object_mut() {
                            o.remove("tags");
                        }
                    }
                }
                return Ok(OpOutput::json(
                    json!({"taskSets": found, "failures": failures}),
                ));
            }
        };
        Ok(OpOutput::json(json!({"taskSet": out})))
    }
}
