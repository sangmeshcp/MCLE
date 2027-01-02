//! Job definitions and their revisions.

use crate::{page, refused, short, spec, tags, text, valid_name, Batch, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

/// `attemptDurationSeconds`, checked.
pub(crate) fn timeout(v: &Value) -> Result<(), CloudError> {
    match v["attemptDurationSeconds"].as_u64() {
        Some(n) if n < 60 => Err(refused("attemptDurationSeconds must be at least 60")),
        _ => Ok(()),
    }
}

pub(crate) fn retry(v: &Value) -> Result<(), CloudError> {
    if v["attempts"]
        .as_u64()
        .is_some_and(|n| !(1..=10).contains(&n))
    {
        return Err(refused("retryStrategy.attempts must be from 1 to 10"));
    }
    for rule in v["evaluateOnExit"].as_array().into_iter().flatten() {
        if !text(&rule["action"]).eq_ignore_ascii_case("RETRY")
            && !text(&rule["action"]).eq_ignore_ascii_case("EXIT")
        {
            return Err(refused("evaluateOnExit.action must be RETRY or EXIT"));
        }
    }
    Ok(())
}

impl Batch {
    /// The definition `name`, `name:revision` or an ARN stands for; without a revision, the
    /// latest active one.
    pub(crate) fn definition(
        &self,
        place: &Place,
        reference: &str,
    ) -> Result<(String, Value), CloudError> {
        let named = short(reference, "job-definition");
        let missing = || refused(format!("JobDefinition {named} does not exist"));
        if named.contains(':') {
            let key = place.key(named);
            return self
                .definitions
                .get(&place.sb, &key)
                .map(|d| (key, d))
                .ok_or_else(missing);
        }
        self.definitions
            .list(&place.sb, &place.key(&format!("{named}:")))
            .into_iter()
            .filter(|(_, d)| d["status"] == "ACTIVE")
            .max_by_key(|(_, d)| d["revision"].as_u64())
            .ok_or_else(missing)
    }

    pub(crate) fn register(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["jobDefinitionName"]);
        valid_name("jobDefinition", name)?;
        if b["type"] != "container" {
            return Err(refused("MCLE runs only job definitions of type container"));
        }
        for member in ["nodeProperties", "eksProperties", "ecsProperties"] {
            if !b[member].is_null() {
                return Err(refused(format!("MCLE does not support {member}")));
            }
        }
        let platforms = b["platformCapabilities"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let fargate = platforms.iter().any(|p| p == "FARGATE");
        spec::check_properties(&b["containerProperties"], fargate)?;
        retry(&b["retryStrategy"])?;
        timeout(&b["timeout"])?;
        if !b["consumableResourceProperties"].is_null() {
            // The resources must exist; the definition keeps them as written.
            self.resolved_requirements(place, &b["consumableResourceProperties"])?;
        }
        let _guard = self.lock();
        let revision = self
            .definitions
            .list(&place.sb, &place.key(&format!("{name}:")))
            .iter()
            .filter_map(|(_, d)| d["revision"].as_u64())
            .max()
            .unwrap_or(0)
            + 1;
        let arn = place.arn(&format!("job-definition/{name}:{revision}"));
        let mut record = json!({
            "jobDefinitionName": name,
            "jobDefinitionArn": arn,
            "revision": revision,
            "status": "ACTIVE",
            "type": "container",
            "containerOrchestrationType": "ECS",
            "parameters": b["parameters"].as_object().cloned().unwrap_or_default(),
            "tags": tags(&b["tags"], Map::new())?,
        });
        for member in [
            "platformCapabilities",
            "containerProperties",
            "retryStrategy",
            "timeout",
            "schedulingPriority",
            "propagateTags",
            "consumableResourceProperties",
        ] {
            if !b[member].is_null() {
                record[member] = b[member].clone();
            }
        }
        self.definitions.put(
            &place.sb,
            &place.key(&format!("{name}:{revision}")),
            &record,
        )?;
        Ok(json!({"jobDefinitionName": name, "jobDefinitionArn": arn, "revision": revision}))
    }

    pub(crate) fn describe_definitions(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let wanted: Vec<&str> = b["jobDefinitions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| short(text(v), "job-definition"))
            .collect();
        let items = self
            .definitions
            .list(&place.sb, &place.prefix())
            .into_iter()
            .filter(|(k, d)| {
                let named = k.rsplit('/').next().unwrap_or_default();
                (wanted.is_empty() || wanted.contains(&named))
                    && b["jobDefinitionName"]
                        .as_str()
                        .is_none_or(|n| d["jobDefinitionName"] == n)
                    && b["status"].as_str().is_none_or(|s| d["status"] == s)
            })
            .collect();
        page(b, "jobDefinitions", items)
    }

    pub(crate) fn deregister(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let reference = text(&b["jobDefinition"]);
        if !short(reference, "job-definition").contains(':') {
            return Err(refused(
                "DeregisterJobDefinition needs name:revision or an ARN",
            ));
        }
        let _guard = self.lock();
        let (key, mut record) = self.definition(place, reference)?;
        record["status"] = json!("INACTIVE");
        self.definitions.put(&place.sb, &key, &record)?;
        Ok(json!({}))
    }
}
