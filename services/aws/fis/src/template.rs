//! Experiment templates: targets, actions and stop conditions, checked when written.

use crate::{conflict, invalid, missing, public, tags, text, Fis, Place};
use mcle_sdk::{CloudError, OpInput};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

/// A target an action takes: its key and resource type.
type Target = Option<(&'static str, &'static str)>;

/// An action MCLE performs: its id, its parameters and the target it takes.
const ACTIONS: [(&str, &[&str], Target); 5] = [
    ("aws:fis:wait", &["duration"], None),
    (
        "aws:ec2:stop-instances",
        &["startInstancesAfterDuration"],
        Some(("Instances", "aws:ec2:instance")),
    ),
    (
        "aws:ec2:reboot-instances",
        &[],
        Some(("Instances", "aws:ec2:instance")),
    ),
    (
        "aws:ec2:terminate-instances",
        &[],
        Some(("Instances", "aws:ec2:instance")),
    ),
    ("aws:ecs:stop-task", &[], Some(("Tasks", "aws:ecs:task"))),
];

/// Seconds of an ISO 8601 duration of hours, minutes and seconds, at most 12 hours.
pub(crate) fn seconds(duration: &str) -> Option<u64> {
    let mut rest = duration.strip_prefix("PT")?;
    let mut total: u64 = 0;
    for (unit, size) in [('H', 3600), ('M', 60), ('S', 1)] {
        if let Some((n, after)) = rest.split_once(unit) {
            total = total.checked_add(n.parse::<u64>().ok()?.checked_mul(size)?)?;
            rest = after;
        }
    }
    (rest.is_empty() && (1..=43_200).contains(&total)).then_some(total)
}

/// How many of `all` targets a selection mode picks.
pub(crate) fn selected(mode: &str, all: usize) -> Option<usize> {
    let inner = |name: &str| {
        mode.strip_prefix(name)?
            .strip_prefix('(')?
            .strip_suffix(')')?
            .parse::<usize>()
            .ok()
    };
    if mode == "ALL" {
        return Some(all);
    }
    if let Some(n) = inner("COUNT") {
        return (n > 0).then_some(n.min(all));
    }
    inner("PERCENT")
        .filter(|p| (1..=100).contains(p))
        .map(|p| all * p / 100)
}

fn targets(given: &Value) -> Result<(), CloudError> {
    for (name, t) in given.as_object().into_iter().flatten() {
        let kind = text(&t["resourceType"]);
        if !matches!(kind, "aws:ec2:instance" | "aws:ecs:task") {
            return Err(invalid(format!("MCLE does not target {kind}")));
        }
        for member in ["filters", "parameters"] {
            let used = t[member].as_array().is_some_and(|a| !a.is_empty())
                || t[member].as_object().is_some_and(|o| !o.is_empty());
            if used {
                return Err(invalid(format!("MCLE does not support target {member}")));
            }
        }
        if selected(text(&t["selectionMode"]), 1).is_none() {
            return Err(invalid(format!("Target {name} has no valid selectionMode")));
        }
        let arns = t["resourceArns"].as_array().is_some_and(|a| !a.is_empty());
        let tagged = t["resourceTags"].as_object().is_some_and(|o| !o.is_empty());
        if arns == tagged {
            return Err(invalid(format!(
                "Target {name} needs resourceArns or resourceTags, not both"
            )));
        }
        if tagged && kind != "aws:ec2:instance" {
            return Err(invalid("MCLE selects only EC2 instances by tag"));
        }
    }
    Ok(())
}

fn actions(given: &Value, targets: &Value) -> Result<(), CloudError> {
    let all = given
        .as_object()
        .filter(|a| !a.is_empty() && a.len() <= 20)
        .ok_or_else(|| invalid("actions holds 1 to 20 actions"))?;
    for (name, action) in all {
        let id = text(&action["actionId"]);
        let Some((_, parameters, target)) = ACTIONS.iter().find(|a| a.0 == id) else {
            return Err(invalid(format!("MCLE does not perform the action {id}")));
        };
        for (key, value) in action["parameters"].as_object().into_iter().flatten() {
            if !parameters.contains(&key.as_str()) {
                return Err(invalid(format!("{id} has no parameter {key} in MCLE")));
            }
            if seconds(text(value)).is_none() {
                return Err(invalid(format!("{key} is not a duration up to PT12H")));
            }
        }
        if id == "aws:fis:wait" && action["parameters"]["duration"].is_null() {
            return Err(invalid("aws:fis:wait needs a duration"));
        }
        if let Some((key, kind)) = target {
            let named = text(&action["targets"][*key]);
            if targets[named]["resourceType"] != *kind {
                return Err(invalid(format!(
                    "Action {name} needs a {key} target of type {kind}"
                )));
            }
        }
        for before in action["startAfter"].as_array().into_iter().flatten() {
            if !all.contains_key(text(before)) {
                return Err(invalid(format!("Action {name} starts after no action")));
            }
        }
    }
    // Every action can be reached: startAfter has no cycle.
    let mut done = BTreeSet::new();
    while done.len() < all.len() {
        let before = done.len();
        for (name, action) in all {
            let mut waits = action["startAfter"].as_array().into_iter().flatten();
            if waits.all(|w| done.contains(text(w))) {
                done.insert(name.as_str());
            }
        }
        if done.len() == before {
            return Err(invalid("The actions wait for each other in a cycle"));
        }
    }
    Ok(())
}

/// The whole of a template, after a create or an update.
fn check(record: &Value) -> Result<(), CloudError> {
    let description = text(&record["description"]);
    if description.is_empty() || description.len() > 512 {
        return Err(invalid("description has 1 to 512 characters"));
    }
    targets(&record["targets"])?;
    actions(&record["actions"], &record["targets"])?;
    let conditions = record["stopConditions"]
        .as_array()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| invalid("stopConditions is required; use source none for none"))?;
    for c in conditions {
        match text(&c["source"]) {
            "none" => {}
            "aws:cloudwatch:alarm" if text(&c["value"]).contains(":alarm:") => {}
            _ => {
                return Err(invalid(
                    "A stop condition is none or a CloudWatch alarm ARN",
                ))
            }
        }
    }
    if text(&record["roleArn"]).is_empty() {
        return Err(invalid("roleArn is required"));
    }
    let options = &record["experimentOptions"];
    if options["accountTargeting"] == "multi-account" {
        return Err(invalid("MCLE runs experiments in one account"));
    }
    Ok(())
}

const MEMBERS: [&str; 6] = [
    "description",
    "targets",
    "actions",
    "stopConditions",
    "roleArn",
    "experimentOptions",
];

fn refuse_outputs(b: &Value) -> Result<(), CloudError> {
    for member in ["logConfiguration", "experimentReportConfiguration"] {
        if !b[member].is_null() {
            return Err(invalid(format!("MCLE does not support {member}")));
        }
    }
    Ok(())
}

impl Fis {
    pub(crate) fn template(&self, place: &Place, id: &str) -> Result<(String, Value), CloudError> {
        let key = place.key(id);
        match self.templates.get(&place.sb, &key) {
            Some(r) if !id.is_empty() => Ok((key, r)),
            _ => Err(missing("Experiment template", id)),
        }
    }

    pub(crate) fn create_template(&self, place: &Place, b: &Value) -> Result<Value, CloudError> {
        refuse_outputs(b)?;
        let token = text(&b["clientToken"]);
        let mut record = Map::new();
        for member in MEMBERS {
            if !b[member].is_null() {
                record.insert(member.into(), b[member].clone());
            }
        }
        let mut record = Value::Object(record);
        check(&record)?;
        record["tags"] = tags(&b["tags"], Map::new())?;
        let _guard = self.lock();
        let existing = self
            .templates
            .list(&place.sb, &place.key(""))
            .into_iter()
            .find(|(_, t)| !token.is_empty() && t["_token"] == token);
        if let Some((_, t)) = existing {
            if MEMBERS.iter().any(|m| t[*m] != record[*m]) {
                return Err(conflict("The clientToken was used for another template"));
            }
            return Ok(json!({ "experimentTemplate": public(&t) }));
        }
        let id = format!("EXT{}", self.host.ids.alnum(16));
        let now = self.now();
        record["id"] = json!(id);
        record["arn"] = json!(place.arn(&format!("experiment-template/{id}")));
        record["creationTime"] = json!(now);
        record["lastUpdateTime"] = json!(now);
        record["_token"] = json!(token);
        self.templates.put(&place.sb, &place.key(&id), &record)?;
        Ok(json!({ "experimentTemplate": public(&record) }))
    }

    pub(crate) fn update_template(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        refuse_outputs(b)?;
        let _guard = self.lock();
        let (key, mut record) = self.template(place, input.param("id").unwrap_or_default())?;
        for member in MEMBERS {
            if !b[member].is_null() {
                record[member] = b[member].clone();
            }
        }
        check(&record)?;
        record["lastUpdateTime"] = json!(self.now());
        self.templates.put(&place.sb, &key, &record)?;
        Ok(json!({ "experimentTemplate": public(&record) }))
    }

    pub(crate) fn get_template(&self, place: &Place, input: &OpInput) -> Result<Value, CloudError> {
        let (_, record) = self.template(place, input.param("id").unwrap_or_default())?;
        Ok(json!({ "experimentTemplate": public(&record) }))
    }

    pub(crate) fn delete_template(
        &self,
        place: &Place,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let (key, record) = self.template(place, input.param("id").unwrap_or_default())?;
        self.templates.delete(&place.sb, &key);
        Ok(json!({ "experimentTemplate": public(&record) }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_selection_modes() {
        assert_eq!(seconds("PT1H5M2S"), Some(3902));
        assert_eq!(seconds("PT13H"), None);
        assert_eq!(seconds("1M"), None);
        assert_eq!(selected("COUNT(3)", 2), Some(2));
        assert_eq!(selected("PERCENT(50)", 5), Some(2));
        assert_eq!(selected("SOME", 5), None);
    }
}
