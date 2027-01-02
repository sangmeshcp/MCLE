//! Consumable resources: counted things, such as licences, that a job takes while it runs
//! (`REPLENISHABLE`) or uses up (`NON_REPLENISHABLE`). The scheduler starts a job only when
//! what it asks for is free.

use crate::{page, refused, short, tags, text, valid_name, Batch, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Map, Value};

const KIND: &str = "consumable-resource";
/// Client tokens remembered per resource.
const TOKENS: usize = 20;

fn quantity(v: &Value, what: &str) -> Result<u64, CloudError> {
    v.as_u64()
        .ok_or_else(|| refused(format!("{what} must be a non-negative number")))
}

/// `[{consumableResource, quantity}]` of a job or job definition.
pub(crate) fn requirements(job: &Value) -> impl Iterator<Item = (&str, u64)> {
    job["consumableResourceProperties"]["consumableResourceList"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            (
                short(text(&r["consumableResource"]), KIND),
                r["quantity"].as_u64().unwrap_or(0),
            )
        })
}

fn running(job: &Value) -> bool {
    (job["status"] == "STARTING" || job["status"] == "RUNNING")
        && !job["arrayProperties"]["size"].is_u64()
}

impl Batch {
    fn consumable(&self, place: &Place, reference: &str) -> Result<(String, Value), CloudError> {
        let name = short(reference, KIND).to_string();
        match self.consumables.get(&place.sb, &place.key(&name)) {
            Some(r) if !name.is_empty() => Ok((name, r)),
            _ => Err(refused(format!(
                "Consumable resource {reference} does not exist"
            ))),
        }
    }

    /// The requirements with each resource named by its ARN, checked to exist.
    pub(crate) fn resolved_requirements(
        &self,
        place: &Place,
        properties: &Value,
    ) -> Result<Value, CloudError> {
        let mut out: Vec<Value> = Vec::new();
        for entry in properties["consumableResourceList"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let (_, record) = self.consumable(place, text(&entry["consumableResource"]))?;
            let quantity = quantity(&entry["quantity"], "quantity")?;
            let arn = record["consumableResourceArn"].clone();
            if out.iter().any(|r| r["consumableResource"] == arn) {
                return Err(refused("a consumable resource is listed twice"));
            }
            out.push(json!({"consumableResource": arn, "quantity": quantity}));
        }
        Ok(json!({ "consumableResourceList": out }))
    }

    /// How much of a resource running jobs hold, or, for one that is used up, how much is gone.
    fn in_use(&self, place: &Place, name: &str, record: &Value) -> u64 {
        if record["resourceType"] == "NON_REPLENISHABLE" {
            return record["_consumed"].as_u64().unwrap_or(0);
        }
        self.all_jobs(place)
            .iter()
            .filter(|j| running(j))
            .flat_map(requirements)
            .filter(|(n, _)| *n == name)
            .map(|(_, q)| q)
            .sum()
    }

    /// Whether everything `job` asks for is free now.
    pub(crate) fn can_take(&self, place: &Place, job: &Value) -> bool {
        requirements(job).all(|(name, wanted)| {
            self.consumables
                .get(&place.sb, &place.key(name))
                .is_some_and(|r| {
                    let total = r["totalQuantity"].as_u64().unwrap_or(0);
                    self.in_use(place, name, &r).saturating_add(wanted) <= total
                })
        })
    }

    /// Counts what a starting job uses up, or gives it back where it never started.
    pub(crate) fn consume(&self, place: &Place, job: &Value, give_back: bool) {
        for (name, wanted) in requirements(job) {
            let key = place.key(name);
            let Some(mut r) = self.consumables.get(&place.sb, &key) else {
                continue;
            };
            if r["resourceType"] != "NON_REPLENISHABLE" {
                continue;
            }
            let used = r["_consumed"].as_u64().unwrap_or(0);
            r["_consumed"] = json!(if give_back {
                used.saturating_sub(wanted)
            } else {
                used.saturating_add(wanted)
            });
            let _ = self.consumables.put(&place.sb, &key, &r);
        }
    }

    pub(crate) fn create_consumable(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let name = text(&b["consumableResourceName"]);
        valid_name("consumableResource", name)?;
        let total = match &b["totalQuantity"] {
            Value::Null => 0,
            v => quantity(v, "totalQuantity")?,
        };
        let kind = b["resourceType"].as_str().unwrap_or("REPLENISHABLE");
        if !matches!(kind, "REPLENISHABLE" | "NON_REPLENISHABLE") {
            return Err(refused(
                "resourceType must be REPLENISHABLE or NON_REPLENISHABLE",
            ));
        }
        let _guard = self.lock();
        let key = place.key(name);
        if self.consumables.get(&place.sb, &key).is_some() {
            return Err(refused(format!(
                "Consumable resource {name} already exists"
            )));
        }
        let arn = place.arn(&format!("{KIND}/{name}"));
        let record = json!({
            "consumableResourceName": name,
            "consumableResourceArn": arn,
            "totalQuantity": total,
            "resourceType": kind,
            "createdAt": self.now_ms(),
            "tags": tags(&b["tags"], Map::new())?,
        });
        self.consumables.put(&place.sb, &key, &record)?;
        Ok(json!({"consumableResourceName": name, "consumableResourceArn": arn}))
    }

    fn consumable_view(&self, place: &Place, name: &str, mut record: Value) -> Value {
        let used = self.in_use(place, name, &record);
        let total = record["totalQuantity"].as_u64().unwrap_or(0);
        record["inUseQuantity"] = json!(used);
        record["availableQuantity"] = json!(total.saturating_sub(used));
        if let Some(all) = record.as_object_mut() {
            all.retain(|k, _| !k.starts_with('_'));
        }
        record
    }

    pub(crate) fn describe_consumable(
        &self,
        place: &Place,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let (name, record) = self.consumable(place, text(&b["consumableResource"]))?;
        Ok(self.consumable_view(place, &name, record))
    }

    pub(crate) fn list_consumables(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let mut names = Vec::new();
        for f in b["filters"].as_array().into_iter().flatten() {
            if f["name"] != "CONSUMABLE_RESOURCE_NAME" {
                return Err(refused(format!(
                    "MCLE does not support the filter {}",
                    text(&f["name"])
                )));
            }
            names.extend(
                f["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| text(v).to_string()),
            );
        }
        let wanted = |name: &str| {
            names.is_empty()
                || names.iter().any(|n| match n.strip_suffix('*') {
                    Some(start) => name.starts_with(start),
                    None => name == n,
                })
        };
        let items = self
            .consumables
            .list(&place.sb, &place.prefix())
            .into_iter()
            .filter(|(_, r)| wanted(text(&r["consumableResourceName"])))
            .map(|(key, r)| {
                let name = text(&r["consumableResourceName"]).to_string();
                let mut view = self.consumable_view(place, &name, r);
                if let Some(all) = view.as_object_mut() {
                    for k in ["availableQuantity", "createdAt", "tags"] {
                        all.remove(k);
                    }
                }
                (key, view)
            })
            .collect();
        page(b, "consumableResources", items)
    }

    pub(crate) fn update_consumable(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (name, mut record) = self.consumable(place, text(&b["consumableResource"]))?;
        let answer = |r: &Value| {
            json!({
                "consumableResourceName": r["consumableResourceName"],
                "consumableResourceArn": r["consumableResourceArn"],
                "totalQuantity": r["totalQuantity"],
            })
        };
        let token = text(&b["clientToken"]);
        let mut seen = record["_tokens"].as_array().cloned().unwrap_or_default();
        if !token.is_empty() && seen.iter().any(|t| t == token) {
            return Ok(answer(&record));
        }
        let amount = quantity(&b["quantity"], "quantity")?;
        let total = record["totalQuantity"].as_u64().unwrap_or(0);
        record["totalQuantity"] = json!(match text(&b["operation"]) {
            "SET" => amount,
            "ADD" => total.saturating_add(amount),
            "REMOVE" => total
                .checked_sub(amount)
                .ok_or_else(|| refused("the quantity to remove exceeds the total"))?,
            _ => return Err(refused("operation must be SET, ADD or REMOVE")),
        });
        if !token.is_empty() {
            seen.push(json!(token));
            if seen.len() > TOKENS {
                seen.remove(0);
            }
            record["_tokens"] = json!(seen);
        }
        self.consumables
            .put(&place.sb, &place.key(&name), &record)?;
        Ok(answer(&record))
    }

    pub(crate) fn delete_consumable(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (name, _) = self.consumable(place, text(&b["consumableResource"]))?;
        self.consumables.delete(&place.sb, &place.key(&name));
        Ok(json!({}))
    }

    pub(crate) fn jobs_by_consumable(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        let (name, _) = self.consumable(place, text(&b["consumableResource"]))?;
        let mut filters = Vec::new();
        for f in b["filters"].as_array().into_iter().flatten() {
            let key = text(&f["name"]);
            if !matches!(key, "JOB_STATUS" | "JOB_NAME") {
                return Err(refused(format!("MCLE does not support the filter {key}")));
            }
            let values: Vec<String> = f["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| text(v).to_string())
                .collect();
            filters.push((key, values));
        }
        let mut items: Vec<(String, Value)> = self
            .all_jobs(place)
            .into_iter()
            .filter(|j| !j["arrayProperties"]["size"].is_u64())
            .filter_map(|j| {
                let wanted = requirements(&j).find(|(n, _)| *n == name)?.1;
                let keep = filters.iter().all(|(key, values)| {
                    let field = match *key {
                        "JOB_STATUS" => text(&j["status"]),
                        _ => text(&j["jobName"]),
                    };
                    values.iter().any(|v| match v.strip_suffix('*') {
                        Some(start) => field.starts_with(start),
                        None => field == v,
                    })
                });
                if !keep {
                    return None;
                }
                let mut out = json!({
                    "jobArn": j["jobArn"],
                    "jobQueueArn": j["jobQueue"],
                    "jobName": j["jobName"],
                    "jobStatus": j["status"],
                    "quantity": wanted,
                    "createdAt": j["createdAt"],
                    "jobDefinitionArn": j["jobDefinition"],
                    "consumableResourceProperties": j["consumableResourceProperties"],
                });
                for member in ["shareIdentifier", "statusReason", "startedAt"] {
                    if !j[member].is_null() {
                        out[member] = j[member].clone();
                    }
                }
                Some((text(&j["jobId"]).to_string(), out))
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        page(b, "jobs", items)
    }
}
