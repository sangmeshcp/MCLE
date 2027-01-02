//! Instance groups and fleets: requested capacity, which is always reported as running.

use crate::{invalid, list, page, refused, terminated, text, Emr, Place};
use mcle_sdk::CloudError;
use serde_json::{json, Value};

fn status(cluster_terminated: bool) -> Value {
    let state = if cluster_terminated {
        "TERMINATED"
    } else {
        "RUNNING"
    };
    json!({"State": state, "StateChangeReason": {}, "Timeline": {}})
}

fn group(emr: &Emr, config: &Value) -> Result<Value, CloudError> {
    let role = text(&config["InstanceRole"]);
    if !["MASTER", "CORE", "TASK"].contains(&role) {
        return Err(refused("InstanceRole must be MASTER, CORE or TASK."));
    }
    let count = config["InstanceCount"]
        .as_u64()
        .ok_or_else(|| refused("InstanceCount is required."))?;
    if role == "MASTER" && count != 1 && count != 3 {
        return Err(refused("The master instance group has 1 or 3 instances."));
    }
    if text(&config["InstanceType"]).is_empty() {
        return Err(refused("InstanceType is required."));
    }
    let mut out = json!({
        "Id": emr.id("ig"), "InstanceGroupType": role, "InstanceType": config["InstanceType"],
        "RequestedInstanceCount": count,
        "Market": config["Market"].as_str().unwrap_or("ON_DEMAND"),
        "Configurations": list(&config["Configurations"]),
    });
    out["Name"] = json!(config["Name"].as_str().unwrap_or(role));
    for key in ["BidPrice", "CustomAmiId"] {
        if !config[key].is_null() {
            out[key] = config[key].clone();
        }
    }
    if let Some(ebs) = config["EbsConfiguration"]["EbsOptimized"].as_bool() {
        out["EbsOptimized"] = json!(ebs);
    }
    if !config["AutoScalingPolicy"].is_null() {
        out["AutoScalingPolicy"] = config["AutoScalingPolicy"].clone();
        out["AutoScalingPolicy"]["Status"] = json!({"State": "ATTACHED"});
    }
    Ok(out)
}

fn fleet(emr: &Emr, config: &Value) -> Result<Value, CloudError> {
    let role = text(&config["InstanceFleetType"]);
    if !["MASTER", "CORE", "TASK"].contains(&role) {
        return Err(refused("InstanceFleetType must be MASTER, CORE or TASK."));
    }
    let on_demand = config["TargetOnDemandCapacity"].as_u64().unwrap_or(0);
    let spot = config["TargetSpotCapacity"].as_u64().unwrap_or(0);
    if on_demand + spot == 0 {
        return Err(refused("A fleet needs a target capacity."));
    }
    if role == "MASTER" && on_demand + spot != 1 {
        return Err(refused(
            "The master instance fleet has a target capacity of 1.",
        ));
    }
    let mut out = json!({
        "Id": emr.id("if"), "InstanceFleetType": role,
        "Name": config["Name"].as_str().unwrap_or(role),
        "TargetOnDemandCapacity": on_demand, "TargetSpotCapacity": spot,
        "InstanceTypeSpecifications": list(&config["InstanceTypeConfigs"]),
    });
    for key in ["LaunchSpecifications", "ResizeSpecifications", "Context"] {
        if !config[key].is_null() {
            out[key] = config[key].clone();
        }
    }
    Ok(out)
}

/// One of each role, but for `TASK` where `many` allows it.
fn check_roles(items: &[Value], key: &str, many_tasks: bool) -> Result<(), CloudError> {
    for role in ["MASTER", "CORE", "TASK"] {
        let count = items.iter().filter(|i| i[key] == role).count();
        if count > 1 && (role != "TASK" || !many_tasks) {
            return Err(refused(format!("A cluster has one {role} group or fleet.")));
        }
    }
    Ok(())
}

/// The groups or fleets a new cluster asks for.
pub(crate) fn initial(
    emr: &Emr,
    instances: &Value,
) -> Result<(Vec<Value>, Vec<Value>), CloudError> {
    let mut groups = list(&instances["InstanceGroups"]).to_vec();
    let fleets = list(&instances["InstanceFleets"]);
    let count = instances["InstanceCount"].as_u64();
    let kinds = [!groups.is_empty(), !fleets.is_empty(), count.is_some()];
    if kinds.iter().filter(|k| **k).count() != 1 {
        return Err(refused(
            "Give one of InstanceGroups, InstanceFleets and InstanceCount.",
        ));
    }
    if let Some(count) = count {
        if count == 0 {
            return Err(refused("InstanceCount must be at least 1."));
        }
        let main = &instances["MasterInstanceType"];
        groups.push(json!({"InstanceRole": "MASTER", "InstanceType": main, "InstanceCount": 1}));
        if count > 1 {
            let kind = &instances["SlaveInstanceType"];
            groups.push(
                json!({"InstanceRole": "CORE", "InstanceType": kind, "InstanceCount": count - 1}),
            );
        }
    }
    let groups: Vec<Value> = groups
        .iter()
        .map(|g| group(emr, g))
        .collect::<Result<_, _>>()?;
    let fleets: Vec<Value> = fleets
        .iter()
        .map(|f| fleet(emr, f))
        .collect::<Result<_, _>>()?;
    for (items, key, many) in [
        (&groups, "InstanceGroupType", true),
        (&fleets, "InstanceFleetType", false),
    ] {
        check_roles(items, key, many)?;
        if !items.is_empty() && !items.iter().any(|i| i[key] == "MASTER") {
            return Err(refused("A cluster needs a MASTER group or fleet."));
        }
    }
    Ok((groups, fleets))
}

pub(crate) fn ec2_attributes(body: &Value) -> Value {
    let i = &body["Instances"];
    let mut out = json!({});
    for (from, to) in [
        ("Ec2KeyName", "Ec2KeyName"),
        ("Ec2SubnetId", "Ec2SubnetId"),
        ("Ec2SubnetIds", "RequestedEc2SubnetIds"),
        (
            "EmrManagedMasterSecurityGroup",
            "EmrManagedMasterSecurityGroup",
        ),
        (
            "EmrManagedSlaveSecurityGroup",
            "EmrManagedSlaveSecurityGroup",
        ),
        ("ServiceAccessSecurityGroup", "ServiceAccessSecurityGroup"),
        (
            "AdditionalMasterSecurityGroups",
            "AdditionalMasterSecurityGroups",
        ),
        (
            "AdditionalSlaveSecurityGroups",
            "AdditionalSlaveSecurityGroups",
        ),
    ] {
        if !i[from].is_null() {
            out[to] = i[from].clone();
        }
    }
    if !body["JobFlowRole"].is_null() {
        out["IamInstanceProfile"] = body["JobFlowRole"].clone();
    }
    out
}

impl Emr {
    pub(crate) fn list_groups(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let cluster = self.cluster(place, text(&body["ClusterId"]))?;
        if cluster["InstanceCollectionType"] != "INSTANCE_GROUP" {
            return Err(invalid("The cluster uses instance fleets."));
        }
        let gone = terminated(&cluster);
        let groups = list(&cluster["_groups"])
            .iter()
            .map(|g| {
                let mut g = g.clone();
                g["Status"] = status(gone);
                g["RunningInstanceCount"] = if gone {
                    json!(0)
                } else {
                    g["RequestedInstanceCount"].clone()
                };
                g
            })
            .collect();
        page(body, "InstanceGroups", groups)
    }

    pub(crate) fn list_fleets(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let cluster = self.cluster(place, text(&body["ClusterId"]))?;
        if cluster["InstanceCollectionType"] != "INSTANCE_FLEET" {
            return Err(invalid("The cluster uses instance groups."));
        }
        let gone = terminated(&cluster);
        let fleets = list(&cluster["_fleets"])
            .iter()
            .map(|f| {
                let mut f = f.clone();
                f["Status"] = status(gone);
                for (target, made) in [
                    ("TargetOnDemandCapacity", "ProvisionedOnDemandCapacity"),
                    ("TargetSpotCapacity", "ProvisionedSpotCapacity"),
                ] {
                    f[made] = if gone { json!(0) } else { f[target].clone() };
                }
                f
            })
            .collect();
        page(body, "InstanceFleets", fleets)
    }

    pub(crate) fn add_groups(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["JobFlowId"]))?;
        if cluster["InstanceCollectionType"] != "INSTANCE_GROUP" {
            return Err(invalid("The cluster uses instance fleets."));
        }
        let mut groups = list(&cluster["_groups"]).to_vec();
        let mut ids = Vec::new();
        for config in list(&body["InstanceGroups"]) {
            if config["InstanceRole"] == "MASTER" {
                return Err(refused("A master instance group cannot be added."));
            }
            let group = group(self, config)?;
            ids.push(group["Id"].clone());
            groups.push(group);
        }
        if ids.is_empty() {
            return Err(refused("InstanceGroups is required."));
        }
        check_roles(&groups, "InstanceGroupType", true)?;
        cluster["_groups"] = json!(groups);
        self.save(place, &cluster)?;
        Ok(json!({"JobFlowId": cluster["Id"], "InstanceGroupIds": ids,
                  "ClusterArn": cluster["ClusterArn"]}))
    }

    pub(crate) fn modify_groups(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let changes = list(&body["InstanceGroups"]);
        if changes.is_empty() {
            return Err(refused("InstanceGroups is required."));
        }
        let wanted = text(&changes.first().unwrap_or(&Value::Null)["InstanceGroupId"]).to_string();
        // The cluster may be left out, as its groups' ids say which it is.
        let id = match body["ClusterId"].as_str() {
            Some(id) => id.to_string(),
            None => self
                .all(place)
                .iter()
                .find(|c| list(&c["_groups"]).iter().any(|g| g["Id"] == wanted))
                .map(|c| text(&c["Id"]).to_string())
                .ok_or_else(|| refused(format!("Instance group {wanted} was not found.")))?,
        };
        let mut cluster = self.live(place, &id)?;
        let mut groups = list(&cluster["_groups"]).to_vec();
        for change in changes {
            let group_id = text(&change["InstanceGroupId"]);
            if !change["EC2InstanceIdsToTerminate"].is_null() {
                return Err(refused("MCLE has no instances to terminate by id."));
            }
            let group = groups
                .iter_mut()
                .find(|g| g["Id"] == group_id)
                .ok_or_else(|| refused(format!("Instance group {group_id} was not found.")))?;
            if let Some(count) = change["InstanceCount"].as_u64() {
                if group["InstanceGroupType"] == "MASTER" {
                    return Err(refused("The master instance group cannot be resized."));
                }
                group["RequestedInstanceCount"] = json!(count);
            }
            if !change["ShrinkPolicy"].is_null() {
                group["ShrinkPolicy"] = change["ShrinkPolicy"].clone();
            }
            if !change["Configurations"].is_null() {
                if crate::steps::available(&self.host) {
                    crate::steps::check_configurations(&change["Configurations"])?;
                }
                group["Configurations"] = change["Configurations"].clone();
            }
        }
        cluster["_groups"] = json!(groups);
        self.save(place, &cluster)?;
        Ok(json!({}))
    }

    pub(crate) fn add_fleet(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["ClusterId"]))?;
        if cluster["InstanceCollectionType"] != "INSTANCE_FLEET" {
            return Err(invalid("The cluster uses instance groups."));
        }
        if body["InstanceFleet"]["InstanceFleetType"] != "TASK" {
            return Err(invalid("Only a TASK instance fleet can be added."));
        }
        let fleet = fleet(self, &body["InstanceFleet"])?;
        let mut fleets = list(&cluster["_fleets"]).to_vec();
        fleets.push(fleet.clone());
        check_roles(&fleets, "InstanceFleetType", false)?;
        cluster["_fleets"] = json!(fleets);
        self.save(place, &cluster)?;
        Ok(
            json!({"ClusterId": cluster["Id"], "InstanceFleetId": fleet["Id"],
                  "ClusterArn": cluster["ClusterArn"]}),
        )
    }

    pub(crate) fn modify_fleet(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["ClusterId"]))?;
        let change = &body["InstanceFleet"];
        let id = text(&change["InstanceFleetId"]);
        let mut fleets = list(&cluster["_fleets"]).to_vec();
        let fleet = fleets
            .iter_mut()
            .find(|f| f["Id"] == id)
            .ok_or_else(|| invalid(format!("Instance fleet {id} was not found.")))?;
        for (from, to) in [
            ("TargetOnDemandCapacity", "TargetOnDemandCapacity"),
            ("TargetSpotCapacity", "TargetSpotCapacity"),
            ("ResizeSpecifications", "ResizeSpecifications"),
            ("InstanceTypeConfigs", "InstanceTypeSpecifications"),
        ] {
            if !change[from].is_null() {
                fleet[to] = change[from].clone();
            }
        }
        cluster["_fleets"] = json!(fleets);
        self.save(place, &cluster)?;
        Ok(json!({}))
    }
}
