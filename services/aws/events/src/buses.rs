//! Custom event buses, and rules on them. A rule on a custom bus is kept under the name
//! `<bus>/<rule>`, which its ARN also carries; rule names cannot contain `/`.

use crate::bus::{bus_name, scope};
use crate::{gen, Events};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    Body, CloudError, CrudRecord, CrudTarget, OpInput, OpMeta, OpOutput, RequestContext,
};
use serde_json::{json, Value};

const BUS: &str = "event-bus";

fn not_found(msg: String) -> CloudError {
    CloudError::new(ErrorKind::NotFound, msg).with_code("ResourceNotFoundException")
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("ValidationException")
}

/// A rule's own name, without the bus it may be kept under.
pub(crate) fn short(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// The member of the input that names a rule.
fn rule_field(op: &str) -> Option<&'static str> {
    match op {
        "PutRule" | "DescribeRule" | "DeleteRule" | "EnableRule" | "DisableRule" => Some("Name"),
        "PutTargets" | "RemoveTargets" | "ListTargetsByRule" => Some("Rule"),
        _ => None,
    }
}

pub(crate) fn handles(op: &str, input: &OpInput) -> bool {
    op.contains("EventBus") && op != "PutEvents"
        || op.ends_with("Permission")
        || op == "ListRuleNamesByTarget"
        || matches!(op, "TagResource" | "UntagResource" | "ListTagsForResource")
            && input
                .body_str("ResourceARN")
                .is_some_and(|a| a.contains(":event-bus/"))
}

fn arn(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("arn:aws:events:{region}:{account}:event-bus/{name}")
}

fn id(ctx: &RequestContext, name: &str) -> String {
    let (account, region) = scope(ctx);
    format!("{account}/{region}/{name}")
}

impl Events {
    fn buses(&self) -> CrudEngine {
        CrudEngine::new(&self.host)
    }

    /// The record of a bus. The default bus exists without one.
    pub(crate) fn find_bus(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<CrudRecord, CloudError> {
        let engine = self.buses();
        if let Some(r) = engine.get(&ctx.sandbox, BUS, &id(ctx, name)) {
            return Ok(r);
        }
        if name != "default" {
            return Err(not_found(format!("Event bus {name} does not exist.")));
        }
        let (account, region) = scope(ctx);
        let target = CrudTarget {
            id: id(ctx, name),
            name: name.to_string(),
            parent: format!("{account}/{region}"),
        };
        let body = json!({"Name": name, "Arn": arn(ctx, name), "Tags": []});
        engine.create(&ctx.sandbox, BUS, &target, body.clone())?;
        engine
            .get(&ctx.sandbox, BUS, &target.id)
            .ok_or_else(|| CloudError::internal("default event bus"))
    }

    /// The rules of the request's account and region on `bus`.
    fn rules_on(&self, ctx: &RequestContext, bus: &str) -> Vec<CrudRecord> {
        let prefix = id(ctx, "");
        let mut rules = self.generic.engine().list(&ctx.sandbox, "rule", "");
        rules.retain(|r| {
            r.id.starts_with(&prefix) && bus_name(r.body["EventBusName"].as_str()) == bus
        });
        rules.sort_by(|a, b| a.name.cmp(&b.name));
        rules
    }

    /// Rewrites a rule operation's input to the name the rule is kept under.
    pub(crate) fn qualify(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &mut OpInput,
    ) -> Result<(), CloudError> {
        if let Some(field) = rule_field(op) {
            let bus = bus_name(input.body_str("EventBusName")).to_string();
            if op == "PutRule" {
                if bus != "default" {
                    self.find_bus(ctx, &bus)?;
                }
                input.body["EventBusName"] = json!(bus);
            }
            if let Some(name) = input.body_str(field).map(str::to_string) {
                if name.contains('/') {
                    return Err(invalid(format!(
                        "1 validation error detected: Value '{name}' at '{field}' failed to satisfy constraint: Member must satisfy regular expression pattern: [\\.\\-_A-Za-z0-9]+"
                    )));
                }
                if bus != "default" {
                    input.body[field] = json!(format!("{bus}/{name}"));
                }
            }
        }
        // A tag call names a rule by ARN, `rule/<bus>/<name>` on a custom bus.
        let kept = input
            .body_str("ResourceARN")
            .and_then(|a| a.split_once(":rule/"))
            .map(|(_, n)| n.to_string())
            .filter(|n| n.contains('/'));
        if let Some(kept) = kept {
            input.body["ResourceARN"] = json!(kept);
        }
        Ok(())
    }

    /// Puts a rule's own name back into what an operation returns.
    pub(crate) fn unqualify(out: &mut OpOutput) {
        let Body::Json(v) = &mut out.body else {
            return;
        };
        let strip = |r: &mut Value| {
            if let Some(n) = r["Name"].as_str().map(short).map(str::to_string) {
                r["Name"] = json!(n);
            }
        };
        if v.get("Name").is_some() {
            strip(v);
        }
    }

    /// `EnableRule`, `DisableRule` and `ListRules`, after `qualify`.
    pub(crate) fn rule_op(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        input: OpInput,
    ) -> Result<Value, CloudError> {
        if meta.name == "ListRules" {
            let bus = bus_name(input.body_str("EventBusName")).to_string();
            if bus != "default" {
                self.find_bus(ctx, &bus)?;
            }
            let prefix = input.body_str("NamePrefix").unwrap_or_default().to_string();
            let describe = gen::OPS
                .iter()
                .find(|m| m.name == "DescribeRule")
                .ok_or_else(|| CloudError::internal("DescribeRule missing"))?;
            let mut rules = Vec::new();
            for r in self.rules_on(ctx, &bus) {
                if !short(&r.name).starts_with(&prefix) {
                    continue;
                }
                let mut one = input.clone();
                one.body = json!({"Name": r.name});
                let mut out = self.generic.serve_now(ctx, describe, one)?;
                Self::unqualify(&mut out);
                if let Body::Json(mut v) = out.body {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("Targets");
                        o.remove("Tags");
                    }
                    rules.push(v);
                }
            }
            return Ok(page(&input, "Rules", rules));
        }
        let name = input.body_str("Name").unwrap_or_default();
        let engine = self.generic.engine();
        let rec = engine
            .get(&ctx.sandbox, "rule", &id(ctx, name))
            .ok_or_else(|| {
                not_found(format!(
                    "Rule {} does not exist on EventBus {}.",
                    short(name),
                    bus_name(input.body_str("EventBusName"))
                ))
            })?;
        let mut body = rec.body.clone();
        body["State"] = json!(if meta.name == "EnableRule" {
            "ENABLED"
        } else {
            "DISABLED"
        });
        engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    pub(crate) fn bus_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let engine = self.buses();
        let now = self.host.clock.now().unix_timestamp();
        const SETTINGS: [&str; 4] = [
            "Description",
            "KmsKeyIdentifier",
            "DeadLetterConfig",
            "LogConfig",
        ];
        let settings = |out: &mut Value, from: &Value| {
            for k in SETTINGS {
                if let Some(v) = from.get(k) {
                    out[k] = v.clone();
                }
            }
        };
        Ok(match op {
            "CreateEventBus" => {
                let name = input.body_str("Name").unwrap_or_default();
                let valid = !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
                if !valid || input.body.get("EventSourceName").is_some() {
                    return Err(invalid(format!("Event bus name {name} is not valid.")));
                }
                let (account, region) = scope(ctx);
                let target = CrudTarget {
                    id: id(ctx, name),
                    name: name.to_string(),
                    parent: format!("{account}/{region}"),
                };
                let mut body = json!({
                    "Name": name, "Arn": arn(ctx, name),
                    "Tags": input.body.get("Tags").cloned().unwrap_or(json!([])),
                    "CreationTime": now, "LastModifiedTime": now,
                });
                settings(&mut body, &input.body);
                if name == "default"
                    || engine
                        .create(&ctx.sandbox, BUS, &target, body.clone())?
                        .is_none()
                {
                    return Err(CloudError::new(
                        ErrorKind::Conflict,
                        format!("Event bus {name} already exists."),
                    )
                    .with_code("ResourceAlreadyExistsException"));
                }
                let mut out = json!({"EventBusArn": body["Arn"]});
                settings(&mut out, &body);
                out
            }
            "DescribeEventBus" => {
                let mut b = self.find_bus(ctx, bus_name(input.body_str("Name")))?.body;
                if let Some(o) = b.as_object_mut() {
                    o.remove("Tags");
                    if let Some(s) = o.remove("_Statements") {
                        if s.as_array().is_some_and(|s| !s.is_empty()) {
                            let policy = json!({"Version": "2012-10-17", "Statement": s});
                            o.insert("Policy".into(), json!(policy.to_string()));
                        }
                    }
                }
                b
            }
            "UpdateEventBus" => {
                let rec = self.find_bus(ctx, bus_name(input.body_str("Name")))?;
                let mut body = rec.body.clone();
                settings(&mut body, &input.body);
                body["LastModifiedTime"] = json!(now);
                engine.replace(&ctx.sandbox, rec, body.clone())?;
                let mut out = json!({"Arn": body["Arn"], "Name": body["Name"]});
                settings(&mut out, &body);
                out
            }
            "DeleteEventBus" => {
                let name = bus_name(input.body_str("Name"));
                if name == "default" {
                    return Err(invalid("Cannot delete event bus default."));
                }
                if !self.rules_on(ctx, name).is_empty() {
                    return Err(invalid(format!(
                        "Event bus {name} has rules; delete them first."
                    )));
                }
                engine.delete(&ctx.sandbox, BUS, &id(ctx, name));
                json!({})
            }
            "ListEventBuses" => {
                self.find_bus(ctx, "default")?;
                let prefix = input.body_str("NamePrefix").unwrap_or_default();
                let at = id(ctx, "");
                let mut all = engine.list(&ctx.sandbox, BUS, "");
                all.retain(|r| r.id.starts_with(&at) && r.name.starts_with(prefix));
                all.sort_by(|a, b| a.name.cmp(&b.name));
                let items = all
                    .into_iter()
                    .map(|r| {
                        let mut v = json!({"Name": r.name, "Arn": r.body["Arn"]});
                        for k in ["Description", "CreationTime", "LastModifiedTime"] {
                            if let Some(x) = r.body.get(k) {
                                v[k] = x.clone();
                            }
                        }
                        v
                    })
                    .collect();
                page(input, "EventBuses", items)
            }
            "PutPermission" => {
                let rec = self.find_bus(ctx, bus_name(input.body_str("EventBusName")))?;
                let mut body = rec.body.clone();
                let statements = match input.body_str("Policy") {
                    Some(p) => serde_json::from_str::<Value>(p)
                        .ok()
                        .and_then(|p| p["Statement"].as_array().cloned())
                        .ok_or_else(|| invalid("Policy is not a valid policy document."))?,
                    None => {
                        let need = |k: &str| {
                            input
                                .body_str(k)
                                .ok_or_else(|| invalid(format!("Parameter {k} is required.")))
                        };
                        let (sid, action, principal) =
                            (need("StatementId")?, need("Action")?, need("Principal")?);
                        let principal = match principal {
                            "*" => json!("*"),
                            account => json!({"AWS": format!("arn:aws:iam::{account}:root")}),
                        };
                        let mut s = json!({
                            "Sid": sid, "Effect": "Allow", "Principal": principal,
                            "Action": action, "Resource": body["Arn"],
                        });
                        if let Some(c) = input.body.get("Condition") {
                            let (Some(t), Some(k), Some(v)) =
                                (c["Type"].as_str(), c["Key"].as_str(), c["Value"].as_str())
                            else {
                                return Err(invalid("Condition needs Type, Key and Value."));
                            };
                            s["Condition"] = json!({ t: { k: v } });
                        }
                        // A statement of the same id is replaced.
                        let mut all = body["_Statements"].as_array().cloned().unwrap_or_default();
                        all.retain(|x| x["Sid"] != sid);
                        all.push(s);
                        all
                    }
                };
                body["_Statements"] = Value::Array(statements);
                engine.replace(&ctx.sandbox, rec, body)?;
                json!({})
            }
            "RemovePermission" => {
                let rec = self.find_bus(ctx, bus_name(input.body_str("EventBusName")))?;
                let mut body = rec.body.clone();
                let mut all = body["_Statements"].as_array().cloned().unwrap_or_default();
                if input.body["RemoveAllPermissions"] == true {
                    all.clear();
                } else {
                    let sid = input.body_str("StatementId").unwrap_or_default();
                    let before = all.len();
                    all.retain(|x| x["Sid"] != sid);
                    if all.len() == before {
                        return Err(not_found(format!(
                            "Statement with the id {sid} does not exist."
                        )));
                    }
                }
                body["_Statements"] = Value::Array(all);
                engine.replace(&ctx.sandbox, rec, body)?;
                json!({})
            }
            "ListRuleNamesByTarget" => {
                let target = input.body_str("TargetArn").unwrap_or_default();
                let names = self
                    .rules_on(ctx, bus_name(input.body_str("EventBusName")))
                    .iter()
                    .filter(|r| {
                        r.body["Targets"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t["Arn"] == target))
                    })
                    .map(|r| json!(short(&r.name)))
                    .collect();
                page(input, "RuleNames", names)
            }
            "ListTagsForResource" | "TagResource" | "UntagResource" => {
                let given = input.body_str("ResourceARN").unwrap_or_default();
                let rec = self.find_bus(ctx, bus_name(Some(given)))?;
                let mut body = rec.body.clone();
                let mut tags = body["Tags"].as_array().cloned().unwrap_or_default();
                if op == "ListTagsForResource" {
                    return Ok(json!({ "Tags": tags }));
                }
                let gone = input.body["TagKeys"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                tags.retain(|t| !gone.contains(&t["Key"]));
                for t in input.body["Tags"].as_array().into_iter().flatten() {
                    tags.retain(|x| x["Key"] != t["Key"]);
                    tags.push(t.clone());
                }
                body["Tags"] = Value::Array(tags);
                engine.replace(&ctx.sandbox, rec, body)?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented("events", op)),
        })
    }
}

/// One page of `items` under `member`, honouring `Limit` and `NextToken`.
fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Value {
    let size = input.body["Limit"]
        .as_u64()
        .map_or(100, |n| n.clamp(1, 100)) as usize;
    let start: usize = input
        .body_str("NextToken")
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let end = start.saturating_add(size);
    let more = end < items.len();
    let shown: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let mut out = json!({ member: shown });
    if more {
        out["NextToken"] = json!(end.to_string());
    }
    out
}
