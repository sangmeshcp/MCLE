//! Instance state and attributes. No machine runs behind an instance, so a change of state
//! completes at once.

use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

/// The types the offerings list; `RunInstances` accepts any.
pub(crate) const TYPES: [&str; 40] = [
    "t2.nano",
    "t2.micro",
    "t2.small",
    "t2.medium",
    "t2.large",
    "t3.nano",
    "t3.micro",
    "t3.small",
    "t3.medium",
    "t3.large",
    "t3.xlarge",
    "t3.2xlarge",
    "t3a.micro",
    "t3a.small",
    "t3a.medium",
    "t4g.nano",
    "t4g.micro",
    "t4g.small",
    "t4g.medium",
    "m5.large",
    "m5.xlarge",
    "m5.2xlarge",
    "m6i.large",
    "m6i.xlarge",
    "m6g.large",
    "m7i.large",
    "m7g.large",
    "c5.large",
    "c5.xlarge",
    "c6i.large",
    "c6g.large",
    "c7g.large",
    "r5.large",
    "r5.xlarge",
    "r6i.large",
    "r6g.large",
    "i3.large",
    "p3.2xlarge",
    "g4dn.xlarge",
    "x2gd.medium",
];

pub(crate) fn state(name: &str) -> Value {
    let code = match name {
        "pending" => 0,
        "running" => 16,
        "shutting-down" => 32,
        "terminated" => 48,
        "stopping" => 64,
        _ => 80,
    };
    json!({"Code": code, "Name": name})
}

fn truthy(v: &Value) -> bool {
    v.as_bool().unwrap_or(v == "true")
}

fn wrong_state(id: &str) -> CloudError {
    invalid(
        "IncorrectInstanceState",
        &format!("The instance '{id}' is not in a state from which it can be changed this way."),
    )
}

/// Refuses an operation that the instance's protection attribute forbids.
pub(crate) fn protected(body: &Value, attribute: &str, id: &str) -> Result<(), CloudError> {
    if body[format!("_{attribute}")] != true {
        return Ok(());
    }
    Err(invalid(
        "OperationNotPermitted",
        &format!(
            "The instance '{id}' may not be changed. Modify its '{attribute}' instance attribute and then try again."
        ),
    ))
}

impl Ec2 {
    pub(crate) fn instance(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let out = match op {
            "StartInstances" | "StopInstances" | "RebootInstances" => {
                let ids = strings(b.get("InstanceId"));
                if ids.is_empty() {
                    return Err(invalid(
                        "MissingParameter",
                        "The request must contain the parameter InstanceId",
                    ));
                }
                if truthy(&b["Hibernate"]) {
                    return Err(invalid(
                        "UnsupportedHibernationConfiguration",
                        "MCLE does not support hibernation",
                    ));
                }
                // All are checked before any changes.
                let mut found = Vec::new();
                for id in ids {
                    let rec = self.need(ctx, "instance", &id)?;
                    let now = rec.body["State"]["Name"].as_str().unwrap_or_default();
                    if matches!(now, "terminated" | "shutting-down")
                        || (op == "RebootInstances" && now != "running")
                    {
                        return Err(wrong_state(&id));
                    }
                    if op == "StopInstances" {
                        protected(&rec.body, "disableApiStop", &id)?;
                    }
                    found.push((id, rec));
                }
                if op == "RebootInstances" {
                    json!({"Return": true})
                } else {
                    let (to, field) = if op == "StartInstances" {
                        ("running", "StartingInstances")
                    } else {
                        ("stopped", "StoppingInstances")
                    };
                    let mut changed = Vec::new();
                    for (id, rec) in found {
                        let previous = rec.body["State"].clone();
                        let mut body = rec.body.clone();
                        body["State"] = state(to);
                        self.save(ctx, rec, body)?;
                        changed.push(json!({"InstanceId": id, "CurrentState": state(to), "PreviousState": previous}));
                    }
                    json!({ field: changed })
                }
            }
            "DescribeInstanceStatus" => {
                let ids = strings(b.get("InstanceId"));
                let parent = Self::parent(ctx).1;
                let recs = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "instance", &parent);
                for id in &ids {
                    if !recs.iter().any(|r| r.name == *id) {
                        return Err(invalid(
                            "InvalidInstanceID.NotFound",
                            &format!("The instance ID '{id}' does not exist"),
                        ));
                    }
                }
                let mut f = filters(input);
                for (name, _) in &mut f {
                    for (asked, member) in [
                        ("instance-state-name", "instance-state.name"),
                        ("instance-state-code", "instance-state.code"),
                        ("instance-status.status", "instance-status.status"),
                    ] {
                        if name == asked {
                            *name = member.into();
                        }
                    }
                }
                let all = truthy(&b["IncludeAllInstances"]);
                let statuses: Vec<Value> = recs
                    .iter()
                    .filter(|r| ids.is_empty() || ids.contains(&r.name))
                    .filter_map(|r| {
                        let running = r.body["State"]["Name"] == "running";
                        if !running && !all {
                            return None;
                        }
                        let health = if running { "ok" } else { "not-applicable" };
                        let summary = json!({"Status": health});
                        Some(json!({
                            "InstanceId": r.name, "InstanceState": r.body["State"],
                            "AvailabilityZone": r.body["Placement"]["AvailabilityZone"],
                            "InstanceStatus": summary, "SystemStatus": summary,
                        }))
                    })
                    .filter(|s| matches(s, &f))
                    .collect();
                json!({ "InstanceStatuses": statuses })
            }
            "ModifyInstanceAttribute" => {
                self.modify_instance(ctx, input)?;
                json!({"Return": true})
            }
            "DescribeInstanceTypeOfferings" => {
                let region = Self::parent(ctx).1;
                let region = region.rsplit('/').next().unwrap_or("us-east-1");
                let kind = b["LocationType"].as_str().unwrap_or("region");
                let locations: Vec<String> = match kind {
                    "region" => vec![region.to_string()],
                    "availability-zone" => ["a", "b", "c"]
                        .iter()
                        .map(|z| format!("{region}{z}"))
                        .collect(),
                    "availability-zone-id" => {
                        let short: String =
                            region.split('-').filter_map(|p| p.chars().next()).collect();
                        let n = region.rsplit('-').next().unwrap_or("1");
                        (1..=3).map(|z| format!("{short}{n}-az{z}")).collect()
                    }
                    other => {
                        return Err(invalid(
                            "InvalidParameterValue",
                            &format!("MCLE does not support the location type '{other}'"),
                        ))
                    }
                };
                let f = filters(input);
                let offerings: Vec<Value> = TYPES
                    .iter()
                    .flat_map(|t| {
                        locations.iter().map(move |l| {
                            json!({"InstanceType": t, "LocationType": kind, "Location": l})
                        })
                    })
                    .filter(|o| matches(o, &f))
                    .collect();
                json!({ "InstanceTypeOfferings": offerings })
            }
            _ => return Err(CloudError::not_implemented("ec2", op)),
        };
        Ok(self.render(ctx, "instance", &out))
    }

    fn modify_instance(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let b = &input.body;
        let id = b["InstanceId"].as_str().unwrap_or_default();
        let rec = self.need(ctx, "instance", id)?;
        let now = rec.body["State"]["Name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if now == "terminated" {
            return Err(wrong_state(id));
        }
        // Either `Name.Value`, or `Attribute` and `Value`.
        let named = |member: &str, attribute: &str| -> Option<Value> {
            let given = b[member].get("Value").cloned();
            given.or_else(|| (b["Attribute"] == attribute).then(|| b["Value"].clone()))
        };
        let mut body = rec.body.clone();
        let mut changed = false;
        for (member, attribute) in [
            ("DisableApiTermination", "disableApiTermination"),
            ("DisableApiStop", "disableApiStop"),
        ] {
            if let Some(v) = named(member, attribute) {
                body[format!("_{attribute}")] = json!(truthy(&v));
                changed = true;
            }
        }
        for (member, attribute) in [
            ("SourceDestCheck", "sourceDestCheck"),
            ("EbsOptimized", "ebsOptimized"),
        ] {
            if let Some(v) = named(member, attribute) {
                body[member] = json!(truthy(&v));
                changed = true;
            }
        }
        if let Some(v) = named(
            "InstanceInitiatedShutdownBehavior",
            "instanceInitiatedShutdownBehavior",
        ) {
            body["_instanceInitiatedShutdownBehavior"] = v;
            changed = true;
        }
        // These need a stopped instance.
        for (member, attribute, field) in [
            ("InstanceType", "instanceType", "InstanceType"),
            ("UserData", "userData", "_userData"),
        ] {
            if let Some(v) = named(member, attribute) {
                if now != "stopped" {
                    return Err(wrong_state(id));
                }
                body[field] = v;
                changed = true;
            }
        }
        let groups = strings(b.get("GroupId"));
        if !groups.is_empty() {
            let groups = groups
                .iter()
                .map(|g| {
                    let group = self.need(ctx, "security_group", g)?;
                    Ok(json!({"GroupId": g, "GroupName": group.body["GroupName"]}))
                })
                .collect::<Result<Vec<_>, CloudError>>()?;
            body["SecurityGroups"] = json!(groups);
            if let Some(n) = body["NetworkInterfaces"].as_array_mut() {
                for n in n {
                    n["Groups"] = json!(groups);
                }
            }
            changed = true;
        }
        for m in b["BlockDeviceMapping"].as_array().into_iter().flatten() {
            let delete = truthy(&m["Ebs"]["DeleteOnTermination"]);
            let found = body["BlockDeviceMappings"]
                .as_array_mut()
                .and_then(|a| a.iter_mut().find(|x| x["DeviceName"] == m["DeviceName"]))
                .ok_or_else(|| {
                    invalid(
                        "InvalidParameterValue",
                        "No device is attached under that name",
                    )
                })?;
            found["Ebs"]["DeleteOnTermination"] = json!(delete);
            changed = true;
        }
        if !changed {
            return Err(invalid(
                "InvalidParameterCombination",
                "MCLE does not support modifying that instance attribute",
            ));
        }
        self.save(ctx, rec, body)?;
        Ok(())
    }
}
