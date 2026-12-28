//! State machine aliases: a name that routes new executions to one or two versions.

use crate::history::seconds;
use crate::{error, page, required, Machine, StepFunctions};
use mcle_sdk::{CloudError, RequestContext, SandboxId};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct Alias {
    description: String,
    /// `(version, weight)`; the weights add up to 100.
    routing: Vec<(u32, u32)>,
    created_ms: i64,
    updated_ms: i64,
}

impl Alias {
    pub(crate) fn uses(&self, version: u32) -> bool {
        self.routing.iter().any(|(v, _)| *v == version)
    }

    /// The version a new execution runs, chosen by `draw`.
    pub(crate) fn choose(&self, draw: u128) -> u32 {
        let mut at = (draw % 100) as u32;
        for (version, weight) in &self.routing {
            if at < *weight {
                return *version;
            }
            at -= weight;
        }
        self.routing.first().map_or(0, |r| r.0)
    }
}

fn validation(message: impl Into<String>) -> CloudError {
    error("ValidationException", message)
}

/// `(machine ARN, alias name)` of an alias ARN.
pub(crate) fn split(arn: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = arn.split(':').collect();
    let is_alias = parts.len() == 8
        && parts[2] == "states"
        && parts[5] == "stateMachine"
        && parts[7].parse::<u32>().is_err();
    is_alias.then(|| (parts[..7].join(":"), parts[7].to_string()))
}

impl StepFunctions {
    fn alias(&self, sb: &SandboxId, arn: &str) -> Result<(Machine, String), CloudError> {
        let (base, name) =
            split(arn).ok_or_else(|| error("InvalidArn", format!("Invalid Arn: '{arn}'")))?;
        match self.machines.get(sb, &base) {
            Some(m) if m.aliases.contains_key(&name) => Ok((m, name)),
            _ => Err(error(
                "ResourceNotFound",
                format!("Resource Not Found: '{arn}'"),
            )),
        }
    }

    /// The routing entries of a request, all naming versions of one machine.
    fn routing(
        &self,
        sb: &SandboxId,
        value: &Value,
    ) -> Result<(Machine, Vec<(u32, u32)>), CloudError> {
        let entries = value.as_array().map(Vec::as_slice).unwrap_or_default();
        if entries.is_empty() || entries.len() > 2 {
            return Err(validation("routingConfiguration has one or two entries"));
        }
        let mut machine: Option<Machine> = None;
        let mut out = Vec::new();
        for e in entries {
            let arn = required(e, "stateMachineVersionArn")?;
            let (m, version) = self.machine(sb, arn)?;
            let version = version.ok_or_else(|| validation("a version ARN is required"))?;
            let weight = e["weight"]
                .as_u64()
                .filter(|w| *w <= 100)
                .ok_or_else(|| validation("a weight is between 0 and 100"))?;
            if machine.as_ref().is_some_and(|o| o.arn != m.arn)
                || out.iter().any(|(v, _)| *v == version)
            {
                return Err(validation(
                    "the entries must name different versions of one state machine",
                ));
            }
            machine = Some(m);
            out.push((version, weight as u32));
        }
        if out.iter().map(|r| r.1).sum::<u32>() != 100 {
            return Err(validation("the weights must add up to 100"));
        }
        let machine = machine.ok_or_else(|| validation("routingConfiguration is empty"))?;
        Ok((machine, out))
    }

    pub(crate) fn create_alias(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let name = required(body, "name")?;
        let ok = !name.is_empty()
            && name.len() <= 80
            && name.parse::<u64>().is_err()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
        if !ok {
            return Err(error("InvalidName", format!("Invalid Name: '{name}'")));
        }
        let (mut m, routing) = self.routing(&ctx.sandbox, &body["routingConfiguration"])?;
        let now = self.now();
        let alias = Alias {
            description: body["description"].as_str().unwrap_or_default().into(),
            routing,
            created_ms: now,
            updated_ms: now,
        };
        let created = match m.aliases.get(name) {
            Some(old) if old.routing == alias.routing && old.description == alias.description => {
                old.created_ms
            }
            Some(_) => {
                return Err(error(
                    "ConflictException",
                    format!("State Machine Alias Already Exists: '{name}'"),
                ));
            }
            None => {
                m.aliases.insert(name.into(), alias);
                self.machines.put(&ctx.sandbox, &m.arn, &m)?;
                now
            }
        };
        Ok(json!({
            "stateMachineAliasArn": format!("{}:{name}", m.arn),
            "creationDate": seconds(created),
        }))
    }

    pub(crate) fn describe_alias(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineAliasArn")?;
        let (m, name) = self.alias(&ctx.sandbox, arn)?;
        let a = &m.aliases[&name];
        let mut out = json!({
            "stateMachineAliasArn": arn,
            "name": name,
            "routingConfiguration": a.routing.iter().map(|(v, w)| json!({
                "stateMachineVersionArn": format!("{}:{v}", m.arn), "weight": w,
            })).collect::<Vec<_>>(),
            "creationDate": seconds(a.created_ms),
            "updateDate": seconds(a.updated_ms),
        });
        if !a.description.is_empty() {
            out["description"] = json!(a.description);
        }
        Ok(out)
    }

    pub(crate) fn update_alias(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineAliasArn")?;
        let (mut m, name) = self.alias(&ctx.sandbox, arn)?;
        let routing = match &body["routingConfiguration"] {
            Value::Null => None,
            v => {
                let (other, routing) = self.routing(&ctx.sandbox, v)?;
                if other.arn != m.arn {
                    return Err(validation("the versions belong to another state machine"));
                }
                Some(routing)
            }
        };
        let description = body["description"].as_str();
        if routing.is_none() && description.is_none() {
            return Err(validation(
                "either description or routingConfiguration is required",
            ));
        }
        let now = self.now();
        if let Some(a) = m.aliases.get_mut(&name) {
            if let Some(r) = routing {
                a.routing = r;
            }
            if let Some(d) = description {
                a.description = d.into();
            }
            a.updated_ms = now;
        }
        self.machines.put(&ctx.sandbox, &m.arn, &m)?;
        Ok(json!({ "updateDate": seconds(now) }))
    }

    pub(crate) fn delete_alias(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let arn = required(body, "stateMachineAliasArn")?;
        let (mut m, name) = self.alias(&ctx.sandbox, arn)?;
        m.aliases.remove(&name);
        self.machines.put(&ctx.sandbox, &m.arn, &m)?;
        Ok(json!({}))
    }

    pub(crate) fn list_aliases(
        &self,
        ctx: &RequestContext,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let (m, _) = self.machine(&ctx.sandbox, required(body, "stateMachineArn")?)?;
        let items = m
            .aliases
            .iter()
            .map(|(name, a)| {
                json!({ "stateMachineAliasArn": format!("{}:{name}", m.arn),
                    "creationDate": seconds(a.created_ms) })
            })
            .collect();
        page(items, body, "stateMachineAliases")
    }
}
