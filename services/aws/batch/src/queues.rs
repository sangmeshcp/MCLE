//! Compute environments, job queues and scheduling policies.

use crate::{page, refused, short, tags, text, valid_name, Batch, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const COMPUTE_TYPES: [&str; 4] = ["EC2", "SPOT", "FARGATE", "FARGATE_SPOT"];

fn state(v: &Value) -> Result<Option<&str>, CloudError> {
    match v.as_str() {
        None => Ok(None),
        Some(s @ ("ENABLED" | "DISABLED")) => Ok(Some(s)),
        Some(_) => Err(refused("state must be ENABLED or DISABLED")),
    }
}

fn check_resources(resources: &Value) -> Result<(), CloudError> {
    let kind = text(&resources["type"]);
    if !COMPUTE_TYPES.contains(&kind) {
        return Err(refused(format!(
            "computeResources.type must be one of {COMPUTE_TYPES:?}"
        )));
    }
    if resources["maxvCpus"].as_u64().is_none() {
        return Err(refused("computeResources.maxvCpus is required"));
    }
    if resources["subnets"].as_array().is_none_or(Vec::is_empty) {
        return Err(refused("computeResources.subnets is required"));
    }
    if !kind.starts_with("FARGATE") && text(&resources["instanceRole"]).is_empty() {
        return Err(refused(
            "computeResources.instanceRole is required for EC2 and SPOT",
        ));
    }
    Ok(())
}

/// The policy's shares, checked.
fn fairshare(v: &Value) -> Result<Value, CloudError> {
    if v["computeReservation"].as_u64().is_some_and(|n| n > 99) {
        return Err(refused("computeReservation must be from 0 to 99"));
    }
    for share in v["shareDistribution"].as_array().into_iter().flatten() {
        if text(&share["shareIdentifier"]).is_empty()
            || share["weightFactor"]
                .as_f64()
                .is_some_and(|w| !(0.0001..=999.9999).contains(&w))
        {
            return Err(refused(
                "each share needs a shareIdentifier and a weightFactor from 0.0001 to 999.9999",
            ));
        }
    }
    Ok(v.clone())
}

impl Batch {
    fn environment(&self, place: &Place, reference: &Value) -> Result<(String, Value), CloudError> {
        let name = short(text(reference), "compute-environment");
        let key = place.key(name);
        match self.environments.get(&place.sb, &key) {
            Some(e) => Ok((key, e)),
            None => Err(refused(format!(
                "Compute environment {name} does not exist"
            ))),
        }
    }

    pub(crate) fn create_environment(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["computeEnvironmentName"]);
        valid_name("computeEnvironment", name)?;
        let kind = text(&b["type"]);
        if !["MANAGED", "UNMANAGED"].contains(&kind) {
            return Err(refused("type must be MANAGED or UNMANAGED"));
        }
        for member in ["eksConfiguration", "ecsSettings", "context"] {
            if !b[member].is_null() {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        if kind == "MANAGED" {
            if b["computeResources"].is_null() {
                return Err(refused("a MANAGED environment needs computeResources"));
            }
            check_resources(&b["computeResources"])?;
        }
        let _guard = self.lock();
        let key = place.key(name);
        if self.environments.get(&place.sb, &key).is_some() {
            return Err(refused("Object already exists"));
        }
        let arn = place.arn(&format!("compute-environment/{name}"));
        let mut record = json!({
            "computeEnvironmentName": name,
            "computeEnvironmentArn": arn,
            "ecsClusterArn": format!("arn:aws:ecs:{}:{}:cluster/AWSBatch-{name}", place.region, place.account),
            "type": kind,
            "state": state(&b["state"])?.unwrap_or("ENABLED"),
            "status": "VALID",
            "statusReason": "ComputeEnvironment Healthy",
            "containerOrchestrationType": "ECS",
            "uuid": self.host.ids.uuid().to_string(),
            "tags": tags(&b["tags"], Map::new())?,
        });
        for member in ["computeResources", "serviceRole", "unmanagedvCpus"] {
            if !b[member].is_null() {
                record[member] = b[member].clone();
            }
        }
        self.environments.put(&place.sb, &key, &record)?;
        Ok(json!({"computeEnvironmentName": name, "computeEnvironmentArn": arn}))
    }

    pub(crate) fn describe_environments(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let items = self.named(
            &self.environments,
            place,
            &b["computeEnvironments"],
            "compute-environment",
        );
        page(b, "computeEnvironments", items)
    }

    /// The records a Describe asks for: those named, or all of them.
    fn named(
        &self,
        store: &mcle_sdk::Store<Value>,
        place: &Place,
        names: &Value,
        kind: &str,
    ) -> Vec<(String, Value)> {
        let all = store.list(&place.sb, &place.prefix());
        match names.as_array().filter(|n| !n.is_empty()) {
            None => all,
            Some(wanted) => all
                .into_iter()
                .filter(|(k, _)| {
                    let name = k.rsplit('/').next().unwrap_or_default();
                    wanted.iter().any(|w| short(text(w), kind) == name)
                })
                .collect(),
        }
    }

    pub(crate) fn update_environment(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        for member in ["eksConfiguration", "ecsSettings", "context"] {
            if !b[member].is_null() {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        let _guard = self.lock();
        let (key, mut record) = self.environment(place, &b["computeEnvironment"])?;
        if let Some(s) = state(&b["state"])? {
            record["state"] = json!(s);
        }
        for member in ["serviceRole", "unmanagedvCpus"] {
            if !b[member].is_null() {
                record[member] = b[member].clone();
            }
        }
        if let Some(changes) = b["computeResources"].as_object() {
            let mut resources = record["computeResources"].clone();
            for (k, v) in changes {
                resources[k] = v.clone();
            }
            check_resources(&resources)?;
            record["computeResources"] = resources;
        }
        self.environments.put(&place.sb, &key, &record)?;
        Ok(json!({
            "computeEnvironmentName": record["computeEnvironmentName"],
            "computeEnvironmentArn": record["computeEnvironmentArn"],
        }))
    }

    pub(crate) fn delete_environment(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let Ok((key, record)) = self.environment(place, &b["computeEnvironment"]) else {
            return Ok(json!({}));
        };
        if record["state"] != "DISABLED" {
            return Err(refused(
                "Cannot delete, compute environment must be DISABLED",
            ));
        }
        let arn = &record["computeEnvironmentArn"];
        let used = self
            .queues
            .list(&place.sb, &place.prefix())
            .iter()
            .any(|(_, q)| {
                q["computeEnvironmentOrder"]
                    .as_array()
                    .is_some_and(|o| o.iter().any(|e| e["computeEnvironment"] == *arn))
            });
        if used {
            return Err(refused(
                "Cannot delete, found existing JobQueue relationship",
            ));
        }
        self.environments.delete(&place.sb, &key);
        Ok(json!({}))
    }

    /// `computeEnvironmentOrder` with each environment named by its ARN.
    fn order(&self, place: &Place, v: &Value) -> Result<Value, CloudError> {
        let list = v
            .as_array()
            .filter(|l| (1..=3).contains(&l.len()))
            .ok_or_else(|| refused("computeEnvironmentOrder needs 1 to 3 environments"))?;
        let mut out = Vec::new();
        for entry in list {
            let order = entry["order"]
                .as_u64()
                .ok_or_else(|| refused("computeEnvironmentOrder needs an order"))?;
            let (_, env) = self.environment(place, &entry["computeEnvironment"])?;
            out.push(json!({"order": order, "computeEnvironment": env["computeEnvironmentArn"]}));
        }
        Ok(json!(out))
    }

    fn policy_arn(&self, place: &Place, v: &Value) -> Result<String, CloudError> {
        let (_, policy) = self.policy(place, v)?;
        Ok(text(&policy["arn"]).to_string())
    }

    pub(crate) fn queue(
        &self,
        place: &Place,
        reference: &Value,
    ) -> Result<(String, Value), CloudError> {
        let name = short(text(reference), "job-queue");
        let key = place.key(name);
        match self.queues.get(&place.sb, &key) {
            Some(q) => Ok((key, q)),
            None => Err(refused(format!("JobQueue {name} does not exist"))),
        }
    }

    pub(crate) fn create_queue(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["jobQueueName"]);
        valid_name("jobQueue", name)?;
        for member in ["serviceEnvironmentOrder", "jobStateTimeLimitActions"] {
            if b[member].as_array().is_some_and(|a| !a.is_empty()) {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        if b["jobQueueType"]
            .as_str()
            .is_some_and(|t| t.starts_with("SAGEMAKER"))
        {
            return Err(refused("MCLE does not support service job queues"));
        }
        let priority = b["priority"]
            .as_u64()
            .ok_or_else(|| refused("priority is required"))?;
        let _guard = self.lock();
        let key = place.key(name);
        if self.queues.get(&place.sb, &key).is_some() {
            return Err(refused("Object already exists"));
        }
        let arn = place.arn(&format!("job-queue/{name}"));
        let mut record = json!({
            "jobQueueName": name,
            "jobQueueArn": arn,
            "state": state(&b["state"])?.unwrap_or("ENABLED"),
            "status": "VALID",
            "statusReason": "JobQueue Healthy",
            "priority": priority,
            "computeEnvironmentOrder": self.order(place, &b["computeEnvironmentOrder"])?,
            "tags": tags(&b["tags"], Map::new())?,
        });
        if !text(&b["schedulingPolicyArn"]).is_empty() {
            record["schedulingPolicyArn"] =
                json!(self.policy_arn(place, &b["schedulingPolicyArn"])?);
        }
        self.queues.put(&place.sb, &key, &record)?;
        Ok(json!({"jobQueueName": name, "jobQueueArn": arn}))
    }

    pub(crate) fn describe_queues(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let items = self.named(&self.queues, place, &b["jobQueues"], "job-queue");
        page(b, "jobQueues", items)
    }

    pub(crate) fn update_queue(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        for member in ["serviceEnvironmentOrder", "jobStateTimeLimitActions"] {
            if b[member].as_array().is_some_and(|a| !a.is_empty()) {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        let _guard = self.lock();
        let (key, mut record) = self.queue(place, &b["jobQueue"])?;
        if let Some(s) = state(&b["state"])? {
            record["state"] = json!(s);
        }
        if let Some(p) = b["priority"].as_u64() {
            record["priority"] = json!(p);
        }
        if b["computeEnvironmentOrder"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            record["computeEnvironmentOrder"] = self.order(place, &b["computeEnvironmentOrder"])?;
        }
        if !text(&b["schedulingPolicyArn"]).is_empty() {
            if record["schedulingPolicyArn"].is_null() {
                return Err(refused(
                    "a scheduling policy can only be added to a queue when it is created",
                ));
            }
            record["schedulingPolicyArn"] =
                json!(self.policy_arn(place, &b["schedulingPolicyArn"])?);
        }
        self.queues.put(&place.sb, &key, &record)?;
        Ok(json!({"jobQueueName": record["jobQueueName"], "jobQueueArn": record["jobQueueArn"]}))
    }

    pub(crate) fn delete_queue(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let Ok((key, record)) = self.queue(place, &b["jobQueue"]) else {
            return Ok(json!({}));
        };
        if record["state"] != "DISABLED" {
            return Err(refused("Cannot delete, JobQueue must be DISABLED"));
        }
        let arn = &record["jobQueueArn"];
        let busy = self
            .jobs
            .list(&place.sb, &place.prefix())
            .iter()
            .any(|(_, j)| j["jobQueue"] == *arn && !crate::jobs::finished(j));
        if busy {
            return Err(refused("Cannot delete, JobQueue has unfinished jobs"));
        }
        self.queues.delete(&place.sb, &key);
        Ok(json!({}))
    }

    fn policy(&self, place: &Place, reference: &Value) -> Result<(String, Value), CloudError> {
        let name = short(text(reference), "scheduling-policy");
        let key = place.key(name);
        match self.policies.get(&place.sb, &key) {
            Some(p) => Ok((key, p)),
            None => Err(refused(format!("Scheduling policy {name} does not exist"))),
        }
    }

    pub(crate) fn create_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["name"]);
        valid_name("schedulingPolicy", name)?;
        if !b["quotaSharePolicy"].is_null() {
            return Err(refused("MCLE does not support quota share policies"));
        }
        let _guard = self.lock();
        let key = place.key(name);
        if self.policies.get(&place.sb, &key).is_some() {
            return Err(refused("Object already exists"));
        }
        let arn = place.arn(&format!("scheduling-policy/{name}"));
        let mut record = json!({"name": name, "arn": arn, "tags": tags(&b["tags"], Map::new())?});
        if !b["fairsharePolicy"].is_null() {
            record["fairsharePolicy"] = fairshare(&b["fairsharePolicy"])?;
        }
        self.policies.put(&place.sb, &key, &record)?;
        Ok(json!({"name": name, "arn": arn}))
    }

    pub(crate) fn describe_policies(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let found: Vec<Value> = b["arns"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| self.policy(place, a).ok())
            .map(|(_, p)| p)
            .collect();
        Ok(json!({ "schedulingPolicies": found }))
    }

    pub(crate) fn list_policies(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let items = self
            .policies
            .list(&place.sb, &place.prefix())
            .into_iter()
            .map(|(k, p)| (k, json!({"arn": p["arn"]})))
            .collect();
        page(b, "schedulingPolicies", items)
    }

    pub(crate) fn update_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        if !b["quotaSharePolicy"].is_null() {
            return Err(refused("MCLE does not support quota share policies"));
        }
        let _guard = self.lock();
        let (key, mut record) = self.policy(place, &b["arn"])?;
        if !b["fairsharePolicy"].is_null() {
            record["fairsharePolicy"] = fairshare(&b["fairsharePolicy"])?;
        }
        self.policies.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }

    pub(crate) fn delete_policy(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let Ok((key, record)) = self.policy(place, &b["arn"]) else {
            return Ok(json!({}));
        };
        let used = self
            .queues
            .list(&place.sb, &place.prefix())
            .iter()
            .any(|(_, q)| q["schedulingPolicyArn"] == record["arn"]);
        if used {
            return Err(refused(
                "Cannot delete, a JobQueue uses the scheduling policy",
            ));
        }
        self.policies.delete(&place.sb, &key);
        Ok(json!({}))
    }
}
