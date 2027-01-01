//! Container instances and their attributes. No ECS agent registers any: they are what
//! `RegisterContainerInstance` is told, and tasks started on one run like any other task.

use crate::tasks::{error, short, text, Place};
use crate::Ecs;
use mcle_engine_compute::Compute;
use mcle_sdk::{Body, CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

const INSTANCES: &str = "ecs_container_instances";
const MAX_CUSTOM_ATTRIBUTES: usize = 10;

fn invalid(msg: impl Into<String>) -> CloudError {
    error("InvalidParameterException", msg)
}

fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

fn page(items: Vec<Value>, field: &str, b: &Value) -> Result<OpOutput, CloudError> {
    let start = match b["nextToken"].as_str() {
        Some(t) => t.parse().map_err(|_| invalid("Invalid token."))?,
        None => 0usize,
    };
    let max = b["maxResults"].as_u64().unwrap_or(100).clamp(1, 100) as usize;
    let mut out = json!({ field: items.iter().skip(start).take(max).collect::<Vec<_>>() });
    if start + max < items.len() {
        out["nextToken"] = json!((start + max).to_string());
    }
    Ok(OpOutput::json(out))
}

impl Ecs {
    /// Sets `registeredContainerInstancesCount` on the clusters of a response.
    pub(crate) fn count_instances(&self, ctx: &RequestContext, out: &mut OpOutput) {
        let place = Place::of(ctx);
        if let Body::Json(v) = &mut out.body {
            for c in v["clusters"].as_array_mut().into_iter().flatten() {
                let name = text(&c["clusterName"]);
                c["registeredContainerInstancesCount"] =
                    json!(self.container_instances(&place, &name).len());
            }
        }
    }

    pub(crate) fn container_instances(&self, place: &Place, cluster: &str) -> Vec<Value> {
        self.host
            .state
            .list(INSTANCES, &place.sb, &place.key(cluster, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn container_instance(&self, place: &Place, cluster: &str, reference: &str) -> Option<Value> {
        self.host
            .state
            .get(INSTANCES, &place.sb, &place.key(cluster, short(reference)))
    }

    fn put_instance(&self, place: &Place, cluster: &str, record: Value) {
        let key = place.key(cluster, &text(&record["_id"]));
        self.host.state.put(INSTANCES, &place.sb, &key, record);
    }

    /// The running tasks on the instance `arn`.
    fn tasks_on(&self, place: &Place, cluster: &str, arn: &str) -> u64 {
        self.tasks(place, cluster)
            .iter()
            .filter(|(_, t, _)| t["containerInstanceArn"] == arn && t["lastStatus"] != "STOPPED")
            .count() as u64
    }

    fn instance_view(&self, place: &Place, cluster: &str, r: &Value, tags: bool) -> Value {
        let mut out = r.clone();
        let arn = text(&r["containerInstanceArn"]);
        let running = self.tasks_on(place, cluster, &arn);
        if let Some(o) = out.as_object_mut() {
            o.remove("_id");
            if !tags {
                o.remove("tags");
            }
        }
        out["runningTasksCount"] = json!(running);
        out["pendingTasksCount"] = json!(0);
        out
    }

    fn register_instance(
        &self,
        place: &Place,
        cluster: &str,
        b: &Value,
    ) -> Result<OpOutput, CloudError> {
        let document: Value = match b["instanceIdentityDocument"].as_str() {
            Some(d) => serde_json::from_str(d)
                .map_err(|_| invalid("The instance identity document is not JSON."))?,
            None => Value::Null,
        };
        let existing = match b["containerInstanceArn"].as_str() {
            Some(arn) => Some(
                self.container_instance(place, cluster, arn)
                    .ok_or_else(|| invalid("The container instance was not found."))?,
            ),
            None => None,
        };
        let mut r = existing.unwrap_or_else(|| {
            let id = self.host.ids.uuid().simple().to_string();
            json!({
                "_id": id,
                "containerInstanceArn": place.arn(&format!("container-instance/{cluster}/{id}")),
                "status": "ACTIVE", "agentConnected": true, "version": 0,
                "registeredAt": self.epoch(), "attachments": [], "attributes": [], "tags": [],
                "registeredResources": [], "remainingResources": [],
            })
        });
        if let Some(id) = document["instanceId"].as_str() {
            r["ec2InstanceId"] = json!(id);
        }
        if !b["totalResources"].is_null() {
            r["registeredResources"] = b["totalResources"].clone();
            r["remainingResources"] = b["totalResources"].clone();
        }
        if !b["versionInfo"].is_null() {
            r["versionInfo"] = b["versionInfo"].clone();
        }
        if !b["attributes"].is_null() {
            r["attributes"] = b["attributes"].clone();
        }
        if !b["tags"].is_null() {
            r["tags"] = b["tags"].clone();
        }
        r["version"] = json!(r["version"].as_u64().unwrap_or(0) + 1);
        self.put_instance(place, cluster, r.clone());
        Ok(OpOutput::json(
            json!({"containerInstance": self.instance_view(place, cluster, &r, true)}),
        ))
    }

    /// `PutAttributes` and `DeleteAttributes`.
    fn change_attributes(
        &self,
        place: &Place,
        cluster: &str,
        put: bool,
        b: &Value,
    ) -> Result<OpOutput, CloudError> {
        let wanted = list(&b["attributes"]);
        if wanted.is_empty() || wanted.len() > 10 {
            return Err(invalid("Give 1 to 10 attributes."));
        }
        let mut changed: Vec<(String, Value)> = Vec::new();
        for a in &wanted {
            let name = text(&a["name"]);
            if name.is_empty() || name.starts_with("ecs.") || name.starts_with("com.amazonaws.") {
                return Err(invalid("The attribute name is missing or reserved."));
            }
            if a["targetType"]
                .as_str()
                .is_some_and(|t| t != "container-instance")
            {
                return Err(invalid("The target type is container-instance."));
            }
            let target = text(&a["targetId"]);
            let id = short(&target).to_string();
            let at = changed.iter().position(|c| c.0 == id);
            let at = match at {
                Some(at) => at,
                None => {
                    let r = self
                        .container_instance(place, cluster, &id)
                        .ok_or_else(|| {
                            error("TargetNotFoundException", "The target was not found.")
                        })?;
                    changed.push((id, r));
                    changed.len() - 1
                }
            };
            let record = &mut changed[at].1;
            let mut held = list(&record["attributes"]);
            held.retain(|h| h["name"] != name.as_str());
            if put {
                let mut entry = json!({"name": name});
                if !a["value"].is_null() {
                    entry["value"] = a["value"].clone();
                }
                held.push(entry);
            }
            if held.len() > MAX_CUSTOM_ATTRIBUTES {
                return Err(error(
                    "AttributeLimitExceededException",
                    "A target holds at most 10 custom attributes.",
                ));
            }
            record["attributes"] = json!(held);
        }
        for (_, record) in changed {
            self.put_instance(place, cluster, record);
        }
        Ok(OpOutput::json(json!({"attributes": wanted})))
    }

    /// The operations that only read and write container instance records.
    pub(crate) fn instance_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        let cluster = self.cluster(&place, &b["cluster"])?;
        match op {
            "RegisterContainerInstance" => self.register_instance(&place, &cluster, b),
            "DeregisterContainerInstance" => {
                let mut r = self
                    .container_instance(
                        &place,
                        &cluster,
                        b["containerInstance"].as_str().unwrap_or_default(),
                    )
                    .ok_or_else(|| invalid("The container instance was not found."))?;
                let arn = text(&r["containerInstanceArn"]);
                if self.tasks_on(&place, &cluster, &arn) > 0 && b["force"] != true {
                    return Err(invalid(
                        "The container instance has running tasks; use force.",
                    ));
                }
                r["status"] = json!("INACTIVE");
                r["agentConnected"] = json!(false);
                let view = self.instance_view(&place, &cluster, &r, true);
                self.host.state.delete(
                    INSTANCES,
                    &place.sb,
                    &place.key(&cluster, &text(&r["_id"])),
                );
                Ok(OpOutput::json(json!({"containerInstance": view})))
            }
            "DescribeContainerInstances" => {
                let wanted = list(&b["containerInstances"]);
                if wanted.is_empty() || wanted.len() > 100 {
                    return Err(invalid("containerInstances takes 1 to 100 entries."));
                }
                let tags = list(&b["include"]).iter().any(|v| v == "TAGS");
                let (mut found, mut failures) = (Vec::new(), Vec::new());
                for w in wanted {
                    let w = text(&w);
                    match self.container_instance(&place, &cluster, &w) {
                        Some(r) => found.push(self.instance_view(&place, &cluster, &r, tags)),
                        None => failures.push(json!({"arn": w, "reason": "MISSING"})),
                    }
                }
                Ok(OpOutput::json(
                    json!({"containerInstances": found, "failures": failures}),
                ))
            }
            "ListContainerInstances" => {
                if b["filter"].as_str().is_some_and(|f| !f.is_empty()) {
                    return Err(invalid("MCLE does not evaluate cluster query filters."));
                }
                let status = b["status"].as_str();
                let arns = self
                    .container_instances(&place, &cluster)
                    .into_iter()
                    .filter(|r| status.is_none_or(|s| r["status"] == s))
                    .map(|r| r["containerInstanceArn"].clone())
                    .collect();
                page(arns, "containerInstanceArns", b)
            }
            "UpdateContainerInstancesState" => {
                let status = b["status"].as_str().unwrap_or_default();
                if !matches!(status, "ACTIVE" | "DRAINING") {
                    return Err(invalid("The status is ACTIVE or DRAINING."));
                }
                let wanted = list(&b["containerInstances"]);
                if wanted.is_empty() || wanted.len() > 10 {
                    return Err(invalid("containerInstances takes 1 to 10 entries."));
                }
                let (mut found, mut failures) = (Vec::new(), Vec::new());
                for w in wanted {
                    let w = text(&w);
                    match self.container_instance(&place, &cluster, &w) {
                        Some(mut r) => {
                            r["status"] = json!(status);
                            r["version"] = json!(r["version"].as_u64().unwrap_or(0) + 1);
                            self.put_instance(&place, &cluster, r.clone());
                            found.push(self.instance_view(&place, &cluster, &r, false));
                        }
                        None => failures.push(json!({"arn": w, "reason": "MISSING"})),
                    }
                }
                Ok(OpOutput::json(
                    json!({"containerInstances": found, "failures": failures}),
                ))
            }
            "PutAttributes" => self.change_attributes(&place, &cluster, true, b),
            "DeleteAttributes" => self.change_attributes(&place, &cluster, false, b),
            _ => {
                if b["targetType"] != "container-instance" {
                    return Err(invalid("The target type is container-instance."));
                }
                let found = self
                    .container_instances(&place, &cluster)
                    .iter()
                    .flat_map(|r| {
                        let target = r["containerInstanceArn"].clone();
                        list(&r["attributes"]).into_iter().map(move |mut a| {
                            a["targetType"] = json!("container-instance");
                            a["targetId"] = target.clone();
                            a
                        })
                    })
                    .filter(|a| {
                        b["attributeName"].as_str().is_none_or(|n| a["name"] == n)
                            && b["attributeValue"].as_str().is_none_or(|v| a["value"] == v)
                    })
                    .collect();
                page(found, "attributes", b)
            }
        }
    }

    pub(crate) async fn start_task(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let place = Place::of(ctx);
        if !Compute::of(&self.host).available() {
            return Err(Compute::unavailable());
        }
        let cluster = self.cluster(&place, &b["cluster"])?;
        let wanted = list(&b["containerInstances"]);
        if wanted.is_empty() || wanted.len() > 10 {
            return Err(invalid("containerInstances takes 1 to 10 entries."));
        }
        if !list(&b["volumeConfigurations"]).is_empty() {
            return Err(invalid("MCLE does not support volumeConfigurations."));
        }
        let def = self
            .resolve(ctx, b["taskDefinition"].as_str().unwrap_or_default())?
            .body;
        if def["status"] != "ACTIVE" {
            return Err(crate::client_error("TaskDefinition is inactive"));
        }
        self.check_pass(ctx, &def).await?;
        let group = b["group"].as_str().map_or_else(
            || format!("family:{}", text(&def["family"])),
            str::to_string,
        );
        let (mut tasks, mut failures) = (Vec::new(), Vec::new());
        for w in wanted {
            let w = text(&w);
            match self.container_instance(&place, &cluster, &w) {
                Some(r) if r["status"] == "ACTIVE" => {
                    let arn = r["containerInstanceArn"].clone();
                    let started = self.start_one(&place, &cluster, &def, b, &group, &arn);
                    tasks.push(started.await?);
                }
                Some(r) => {
                    failures.push(json!({"arn": r["containerInstanceArn"], "reason": "INACTIVE"}))
                }
                None => failures.push(json!({"arn": w, "reason": "MISSING"})),
            }
        }
        Ok(OpOutput::json(
            json!({"tasks": tasks, "failures": failures}),
        ))
    }
}
