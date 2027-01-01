//! Network interfaces and managed prefix lists.

use crate::network::items;
use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};

fn truthy(v: &Value) -> bool {
    v.as_bool().unwrap_or(v == "true")
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

/// The prefix lists AWS owns that configurations look up by name.
fn aws_prefix_lists(region: &str) -> Vec<Value> {
    let mut all: Vec<(String, &str)> = crate::vpc_endpoint::GATEWAY_SERVICES
        .iter()
        .map(|(svc, id)| (format!("com.amazonaws.{region}.{svc}"), *id))
        .collect();
    all.push((
        "com.amazonaws.global.cloudfront.origin-facing".into(),
        "pl-3b927c52",
    ));
    all.into_iter()
        .map(|(name, id)| {
            json!({
                "PrefixListId": id, "PrefixListName": name, "OwnerId": "AWS",
                "PrefixListArn": format!("arn:aws:ec2:{region}:aws:prefix-list/{id}"),
                "AddressFamily": "IPv4", "State": "create-complete", "Version": 1,
                "MaxEntries": 55, "Tags": [],
                "_entries": [{"Cidr": "52.216.0.0/15"}, {"Cidr": "3.5.0.0/19"}],
            })
        })
        .collect()
}

fn view(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

impl Ec2 {
    fn group_list(&self, ctx: &RequestContext, ids: &[String]) -> Result<Vec<Value>, CloudError> {
        ids.iter()
            .map(|g| {
                let group = self.need(ctx, "security_group", g)?;
                Ok(json!({"GroupId": g, "GroupName": group.body["GroupName"]}))
            })
            .collect()
    }

    fn create_interface(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let subnet = self.need(ctx, "subnet", b["SubnetId"].as_str().unwrap_or_default())?;
        let (account, parent) = Self::parent(ctx);
        let vpc = subnet.body["VpcId"].clone();
        let mut groups = strings(b.get("SecurityGroupId"));
        if groups.is_empty() {
            groups = self
                .generic
                .engine()
                .list(&ctx.sandbox, "security_group", &parent)
                .into_iter()
                .filter(|g| g.body["VpcId"] == vpc && g.body["GroupName"] == "default")
                .map(|g| g.name)
                .collect();
        }
        let groups = self.group_list(ctx, &groups)?;
        let mut addresses: Vec<String> = items(&b["PrivateIpAddresses"])
            .iter()
            .filter_map(|a| a["PrivateIpAddress"].as_str().map(str::to_string))
            .collect();
        if let Some(a) = b["PrivateIpAddress"].as_str() {
            addresses.retain(|x| x != a);
            addresses.insert(0, a.to_string());
        }
        // Addresses not asked for come from the subnet's range.
        let base = subnet.body["CidrBlock"]
            .as_str()
            .unwrap_or("10.0.0.0/24")
            .split('.')
            .take(3)
            .collect::<Vec<_>>()
            .join(".");
        let wanted = 1 + number(&b["SecondaryPrivateIpAddressCount"])
            .unwrap_or(0)
            .min(50) as usize;
        while addresses.len() < wanted {
            let host = self.host.ids.pick_alphabet(2, b"123456789");
            let a = format!("{base}.{host}");
            if !addresses.contains(&a) {
                addresses.push(a);
            }
        }
        let dns = |a: &str| format!("ip-{}.ec2.internal", a.replace('.', "-"));
        let listed: Vec<Value> = addresses
            .iter()
            .enumerate()
            .map(|(i, a)| json!({"PrivateIpAddress": a, "PrivateDnsName": dns(a), "Primary": i == 0}))
            .collect();
        let id = self.id("eni");
        let mac: Vec<String> = (0..5)
            .map(|_| self.host.ids.pick_alphabet(2, b"0123456789abcdef"))
            .collect();
        let body = json!({
            "NetworkInterfaceId": id, "SubnetId": subnet.name, "VpcId": vpc,
            "AvailabilityZone": subnet.body["AvailabilityZone"], "OwnerId": account,
            "PrivateIpAddress": addresses[0], "PrivateDnsName": dns(&addresses[0]),
            "PrivateIpAddresses": listed, "MacAddress": format!("02:{}", mac.join(":")),
            "Description": b["Description"].as_str().unwrap_or_default(),
            "InterfaceType": b["InterfaceType"].as_str().unwrap_or("interface"),
            "RequesterManaged": false, "Status": "available", "Groups": groups,
            "SourceDestCheck": true, "Ipv6Addresses": [],
            "Tags": Self::tags_for(input, "network-interface"),
        });
        self.create(ctx, "network_interface", &id, body.clone())?;
        Ok(json!({ "NetworkInterface": body }))
    }

    /// Keeps an instance's list of interfaces in step with one interface.
    pub(crate) fn mirror(
        &self,
        ctx: &RequestContext,
        instance: &str,
        eni: &str,
    ) -> Result<(), CloudError> {
        let Some(rec) = self.get(ctx, "instance", instance) else {
            return Ok(());
        };
        let mut list = items(&rec.body["NetworkInterfaces"]);
        list.retain(|n| n["NetworkInterfaceId"] != eni);
        if let Some(n) = self.get(ctx, "network_interface", eni) {
            if n.body["Attachment"]["InstanceId"] == instance {
                list.push(n.body);
            }
        }
        let mut body = rec.body.clone();
        body["NetworkInterfaces"] = json!(list);
        self.save(ctx, rec, body)?;
        Ok(())
    }

    fn interface_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "network_interface";
        let b = &input.body;
        let id = b["NetworkInterfaceId"].as_str().unwrap_or_default();
        let ok = json!({"Return": true});
        let out = match op {
            "CreateNetworkInterface" => self.create_interface(ctx, input)?,
            "DeleteNetworkInterface" => {
                let rec = self.need(ctx, TY, id)?;
                if rec.body["Status"] == "in-use" {
                    return Err(invalid(
                        "InvalidNetworkInterface.InUse",
                        &format!("Interface: {id} in use."),
                    ));
                }
                self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
                ok
            }
            "AttachNetworkInterface" => {
                let rec = self.need(ctx, TY, id)?;
                let iid = b["InstanceId"].as_str().unwrap_or_default();
                let instance = self.need(ctx, "instance", iid)?.body;
                if rec.body["Status"] == "in-use" {
                    return Err(invalid(
                        "InvalidNetworkInterface.InUse",
                        &format!("Interface: {id} in use."),
                    ));
                }
                let index = number(&b["DeviceIndex"]).unwrap_or(0);
                if items(&instance["NetworkInterfaces"])
                    .iter()
                    .any(|n| number(&n["Attachment"]["DeviceIndex"]) == Some(index))
                {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("Instance '{iid}' already has an interface attached at device index '{index}'."),
                    ));
                }
                let attachment = self.id("eni-attach");
                let mut body = rec.body.clone();
                body["Status"] = json!("in-use");
                body["Attachment"] = json!({
                    "AttachmentId": attachment, "InstanceId": iid, "DeviceIndex": index,
                    "Status": "attached", "DeleteOnTermination": false, "AttachTime": self.now(),
                });
                self.save(ctx, rec, body)?;
                self.mirror(ctx, iid, id)?;
                json!({"AttachmentId": attachment, "NetworkCardIndex": 0})
            }
            "DetachNetworkInterface" => {
                let attachment = b["AttachmentId"].as_str().unwrap_or_default();
                let parent = Self::parent(ctx).1;
                let rec = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, TY, &parent)
                    .into_iter()
                    .find(|n| n.body["Attachment"]["AttachmentId"] == attachment)
                    .ok_or_else(|| {
                        invalid(
                            "InvalidAttachmentID.NotFound",
                            &format!("The attachment '{attachment}' does not exist"),
                        )
                    })?;
                if number(&rec.body["Attachment"]["DeviceIndex"]) == Some(0) {
                    return Err(invalid(
                        "OperationNotPermitted",
                        "The network interface at device index 0 cannot be detached.",
                    ));
                }
                let iid = rec.body["Attachment"]["InstanceId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let eni = rec.name.clone();
                let mut body = rec.body.clone();
                body["Status"] = json!("available");
                if let Some(o) = body.as_object_mut() {
                    o.remove("Attachment");
                }
                self.save(ctx, rec, body)?;
                self.mirror(ctx, &iid, &eni)?;
                ok
            }
            "ModifyNetworkInterfaceAttribute" => {
                let rec = self.need(ctx, TY, id)?;
                let mut body = rec.body.clone();
                let mut changed = false;
                if let Some(v) = b["Description"].get("Value") {
                    body["Description"] = v.clone();
                    changed = true;
                }
                if let Some(v) = b["SourceDestCheck"].get("Value") {
                    body["SourceDestCheck"] = json!(truthy(v));
                    changed = true;
                }
                let groups = strings(b.get("SecurityGroupId"));
                if !groups.is_empty() {
                    body["Groups"] = json!(self.group_list(ctx, &groups)?);
                    changed = true;
                }
                if let Some(a) = b.get("Attachment") {
                    if body["Attachment"]["AttachmentId"] != a["AttachmentId"] {
                        return Err(invalid(
                            "InvalidAttachmentID.NotFound",
                            "The attachment does not exist",
                        ));
                    }
                    body["Attachment"]["DeleteOnTermination"] =
                        json!(truthy(&a["DeleteOnTermination"]));
                    changed = true;
                }
                if !changed {
                    return Err(invalid(
                        "InvalidParameterCombination",
                        "MCLE does not support modifying that interface attribute",
                    ));
                }
                let iid = body["Attachment"]["InstanceId"]
                    .as_str()
                    .map(str::to_string);
                self.save(ctx, rec, body)?;
                if let Some(iid) = iid {
                    self.mirror(ctx, &iid, id)?;
                }
                ok
            }
            _ => {
                let body = self.need(ctx, TY, id)?.body;
                let mut out = json!({ "NetworkInterfaceId": id });
                match b["Attribute"].as_str().unwrap_or_default() {
                    "description" => out["Description"] = json!({"Value": body["Description"]}),
                    "sourceDestCheck" => {
                        out["SourceDestCheck"] = json!({"Value": body["SourceDestCheck"]})
                    }
                    "groupSet" => out["Groups"] = body["Groups"].clone(),
                    "attachment" => out["Attachment"] = body["Attachment"].clone(),
                    other => {
                        return Err(invalid(
                            "InvalidParameterValue",
                            &format!("MCLE does not support the interface attribute '{other}'"),
                        ))
                    }
                }
                out
            }
        };
        Ok(self.render(ctx, TY, &out))
    }

    fn prefix_list_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "prefix_list";
        let b = &input.body;
        let (account, parent) = Self::parent(ctx);
        let region = parent.rsplit('/').next().unwrap_or_default();
        let mut own: Vec<Value> = self
            .generic
            .engine()
            .list(&ctx.sandbox, TY, &parent)
            .into_iter()
            .map(|r| r.body)
            .collect();
        own.sort_by_key(|v| v["PrefixListId"].as_str().map(str::to_string));
        let not_found = |id: &str| {
            invalid(
                "InvalidPrefixListID.NotFound",
                &format!("The prefix list ID '{id}' does not exist"),
            )
        };
        let out = match op {
            "DescribeManagedPrefixLists" => {
                let ids = strings(b.get("PrefixListId"));
                own.extend(aws_prefix_lists(region));
                if let Some(id) = ids
                    .iter()
                    .find(|i| !own.iter().any(|p| p["PrefixListId"] == i.as_str()))
                {
                    return Err(not_found(id));
                }
                let f = filters(input);
                let found: Vec<Value> = own
                    .into_iter()
                    .filter(|p| {
                        ids.is_empty() || ids.iter().any(|i| p["PrefixListId"] == i.as_str())
                    })
                    .filter(|p| matches(p, &f))
                    .map(view)
                    .collect();
                json!({ "PrefixLists": found })
            }
            "GetManagedPrefixListEntries" => {
                let id = b["PrefixListId"].as_str().unwrap_or_default();
                own.extend(aws_prefix_lists(region));
                let list = own
                    .into_iter()
                    .find(|p| p["PrefixListId"] == id)
                    .ok_or_else(|| not_found(id))?;
                if number(&b["TargetVersion"]).is_some_and(|v| Some(v) != number(&list["Version"]))
                {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "MCLE keeps the current version of a prefix list only",
                    ));
                }
                json!({ "Entries": list["_entries"] })
            }
            "CreateManagedPrefixList" => {
                let name = b["PrefixListName"].as_str().unwrap_or_default();
                let family = b["AddressFamily"].as_str().unwrap_or_default();
                let max = number(&b["MaxEntries"]).unwrap_or(0);
                let entries = items(&b["Entry"]);
                if name.is_empty()
                    || name.starts_with("com.amazonaws")
                    || !matches!(family, "IPv4" | "IPv6")
                    || max == 0
                    || entries.len() as u64 > max
                {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "A prefix list needs a name, IPv4 or IPv6, and MaxEntries that holds its entries",
                    ));
                }
                let id = self.id("pl");
                let body = json!({
                    "PrefixListId": id, "PrefixListName": name, "OwnerId": account,
                    "PrefixListArn": format!("arn:aws:ec2:{region}:{account}:prefix-list/{id}"),
                    "AddressFamily": family, "MaxEntries": max, "Version": 1,
                    "State": "create-complete", "Tags": Self::tags_for(input, "prefix-list"),
                    "_entries": entries,
                });
                self.create(ctx, TY, &id, body.clone())?;
                json!({ "PrefixList": view(body) })
            }
            "ModifyManagedPrefixList" => {
                let id = b["PrefixListId"].as_str().unwrap_or_default();
                let rec = self.need(ctx, TY, id)?;
                let mut body = rec.body.clone();
                let version = number(&body["Version"]).unwrap_or(1);
                let (add, remove) = (items(&b["AddEntry"]), items(&b["RemoveEntry"]));
                let mut entries = items(&body["_entries"]);
                if !add.is_empty() || !remove.is_empty() {
                    if number(&b["CurrentVersion"]) != Some(version) {
                        return Err(invalid(
                            "PrefixListVersionMismatch",
                            "The prefix list has been modified since that version",
                        ));
                    }
                    entries.retain(|e| !remove.iter().chain(&add).any(|r| r["Cidr"] == e["Cidr"]));
                    entries.extend(add);
                    body["Version"] = json!(version + 1);
                }
                if let Some(n) = number(&b["MaxEntries"]) {
                    body["MaxEntries"] = json!(n);
                }
                if entries.len() as u64 > number(&body["MaxEntries"]).unwrap_or(0) {
                    return Err(invalid(
                        "PrefixListMaxEntriesExceeded",
                        "The prefix list cannot hold that many entries",
                    ));
                }
                if let Some(n) = b["PrefixListName"].as_str() {
                    body["PrefixListName"] = json!(n);
                }
                body["_entries"] = json!(entries);
                body["State"] = json!("modify-complete");
                self.save(ctx, rec, body.clone())?;
                json!({ "PrefixList": view(body) })
            }
            _ => {
                let id = b["PrefixListId"].as_str().unwrap_or_default();
                let rec = self.need(ctx, TY, id)?;
                let mut body = view(rec.body.clone());
                body["State"] = json!("delete-complete");
                self.generic.engine().delete(&ctx.sandbox, TY, &rec.id);
                json!({ "PrefixList": body })
            }
        };
        Ok(self.render(ctx, TY, &out))
    }

    pub(crate) fn interfaces(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op.contains("PrefixList") {
            self.prefix_list_op(ctx, op, input)
        } else {
            self.interface_op(ctx, op, input)
        }
    }
}
