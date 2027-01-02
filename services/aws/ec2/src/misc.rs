//! Dedicated hosts, instance profile associations, reserved instances, carrier gateways, EBS
//! defaults, snapshot sharing and copying, and the smaller instance, rule and attribute calls.

use crate::common::{
    bad, list, missing, number, opt, page, refuse, shown, tags, text, truthy, unsupported,
};
use crate::{filters, invalid, matches, strings, Ec2};
use mcle_sdk::{CloudError, CrudRecord, CrudTarget, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const HOST: &str = "dedicated_host";
const CARRIER: &str = "carrier_gateway";
const RESERVED: &str = "reserved_instances";
/// The one record holding the EBS settings of a region.
const EBS: &str = "ebs_setting";
const EBS_ID: &str = "ebs-default";

/// Offerings of reserved instances: a made-up catalogue, priced from the on-demand table.
fn offerings(region: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for kind in ["t3.micro", "t3.small", "m5.large", "c5.large", "r5.large"] {
        for (duration, discount) in [(31_536_000_u64, 0.62), (94_608_000, 0.42)] {
            for payment in ["No Upfront", "All Upfront"] {
                let digest = Sha256::digest(format!("{region}/{kind}/{duration}/{payment}"));
                let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
                let id = format!(
                    "{}-{}-{}-{}-{}",
                    &hex[..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..]
                );
                let hourly = crate::spot::on_demand_price(kind) * discount;
                let upfront = payment == "All Upfront";
                let fixed = if upfront {
                    (hourly * duration as f64 / 3600.0).round()
                } else {
                    0.0
                };
                out.push(json!({
                    "ReservedInstancesOfferingId": id, "InstanceType": kind, "Duration": duration,
                    "OfferingType": payment, "OfferingClass": "standard", "Scope": "Region",
                    "ProductDescription": "Linux/UNIX", "InstanceTenancy": "default",
                    "CurrencyCode": "USD", "Marketplace": false, "FixedPrice": fixed, "UsagePrice": 0.0,
                    "RecurringCharges": if upfront { json!([]) } else {
                        json!([{"Amount": (hourly * 1e4).round() / 1e4, "Frequency": "Hourly"}])
                    },
                }));
            }
        }
    }
    out
}

impl Ec2 {
    /// Whether new volumes are encrypted by default, and the key they use.
    pub(crate) fn ebs_default(&self, ctx: &RequestContext) -> (bool, String) {
        let body = self
            .get(ctx, EBS, EBS_ID)
            .map(|r| r.body)
            .unwrap_or_default();
        let key = body["KmsKeyId"]
            .as_str()
            .unwrap_or("alias/aws/ebs")
            .to_string();
        (body["Encrypted"] == true, key)
    }

    fn ebs_settings(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (mut on, mut key) = self.ebs_default(ctx);
        match op {
            "EnableEbsEncryptionByDefault" => on = true,
            "DisableEbsEncryptionByDefault" => on = false,
            "ModifyEbsDefaultKmsKeyId" => {
                key = opt(&input.body, "KmsKeyId")
                    .ok_or_else(|| missing("KmsKeyId"))?
                    .to_string();
            }
            _ => {}
        }
        if op != "GetEbsEncryptionByDefault" {
            let body = json!({"Encrypted": on, "KmsKeyId": key});
            match self.get(ctx, EBS, EBS_ID) {
                Some(rec) => {
                    self.save(ctx, rec, body)?;
                }
                None => self.create(ctx, EBS, EBS_ID, body)?,
            }
        }
        let out = match op {
            "ModifyEbsDefaultKmsKeyId" => json!({ "KmsKeyId": key }),
            "GetEbsEncryptionByDefault" => {
                json!({"EbsEncryptionByDefault": on, "SseType": "sse-ebs"})
            }
            _ => json!({ "EbsEncryptionByDefault": on }),
        };
        Ok(self.render(ctx, EBS, &out))
    }

    fn snapshot_record(&self, ctx: &RequestContext, id: &str) -> Result<CrudRecord, CloudError> {
        self.get(ctx, "snapshot", id).ok_or_else(|| {
            invalid(
                "InvalidSnapshot.NotFound",
                &format!("The snapshot '{id}' does not exist."),
            )
        })
    }

    fn snapshot_attribute(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let id = text(b, "SnapshotId");
        let rec = self.snapshot_record(ctx, &id)?;
        let attribute = text(b, "Attribute");
        let mut held = list(&rec.body["_permissions"]);
        if op == "DescribeSnapshotAttribute" {
            let out = match attribute.as_str() {
                "createVolumePermission" => {
                    json!({"SnapshotId": id, "CreateVolumePermissions": held})
                }
                "productCodes" => json!({"SnapshotId": id, "ProductCodes": []}),
                _ => return Err(bad("Unknown snapshot attribute")),
            };
            return Ok(self.render(ctx, "snapshot", &out));
        }
        if op == "ResetSnapshotAttribute" {
            if attribute != "createVolumePermission" {
                return Err(bad("Only createVolumePermission can be reset"));
            }
            held.clear();
        } else {
            let mut add = list(&b["CreateVolumePermission"]["Add"]);
            let mut remove = list(&b["CreateVolumePermission"]["Remove"]);
            if let Some(kind) = opt(b, "OperationType") {
                let mut named: Vec<Value> = strings(b.get("UserId"))
                    .into_iter()
                    .map(|u| json!({ "UserId": u }))
                    .collect();
                named.extend(
                    strings(b.get("UserGroup"))
                        .into_iter()
                        .map(|g| json!({ "Group": g })),
                );
                if kind == "add" {
                    add.extend(named);
                } else {
                    remove.extend(named);
                }
            }
            if add.is_empty() && remove.is_empty() {
                return Err(bad("No change to createVolumePermission was given"));
            }
            if rec.body["Encrypted"] == true && add.iter().any(|p| p["Group"] == "all") {
                return Err(invalid(
                    "OperationNotPermitted",
                    "Encrypted snapshots cannot be shared publicly",
                ));
            }
            held.retain(|p| !remove.contains(p) && !add.contains(p));
            held.extend(add);
        }
        let mut body = rec.body.clone();
        body["_permissions"] = json!(held);
        self.save(ctx, rec, body)?;
        Ok(self.render(ctx, "snapshot", &json!({"Return": true})))
    }

    fn snapshot_record_of(
        &self,
        ctx: &RequestContext,
        volume: &Value,
        description: &str,
        tags: Value,
    ) -> Result<Value, CloudError> {
        let id = self.id("snap");
        let mut v = json!({
            "SnapshotId": id, "VolumeId": volume["VolumeId"], "VolumeSize": volume["Size"],
            "State": "completed", "Progress": "100%", "StartTime": self.now(),
            "OwnerId": Self::parent(ctx).0, "Description": description,
            "Encrypted": volume["Encrypted"], "StorageTier": "standard", "Tags": tags,
        });
        if let Some(k) = volume.get("KmsKeyId") {
            v["KmsKeyId"] = k.clone();
        }
        self.create(ctx, "snapshot", &id, v.clone())?;
        Ok(v)
    }

    fn copy_or_create_snapshots(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let (account, _) = Self::parent(ctx);
        if op == "CopySnapshot" {
            refuse(b, &["DestinationOutpostArn", "DestinationAvailabilityZone"])?;
            let (region, id) = (text(b, "SourceRegion"), text(b, "SourceSnapshotId"));
            let source = self
                .generic
                .engine()
                .get(
                    &ctx.sandbox,
                    "snapshot",
                    &format!("{account}/{region}/{id}"),
                )
                .ok_or_else(|| {
                    invalid(
                        "InvalidSnapshot.NotFound",
                        &format!("The snapshot '{id}' does not exist in {region}."),
                    )
                })?;
            let copy = self.id("snap");
            let mut v = shown(source.body);
            let (default_on, default_key) = self.ebs_default(ctx);
            let encrypt = truthy(&b["Encrypted"]) || v["Encrypted"] == true || default_on;
            v["SnapshotId"] = json!(copy);
            v["StartTime"] = json!(self.now());
            v["Description"] = json!(b["Description"].as_str().unwrap_or_default());
            v["Encrypted"] = json!(encrypt);
            if encrypt {
                v["KmsKeyId"] = json!(opt(b, "KmsKeyId").unwrap_or(&default_key));
            }
            v["Tags"] = tags(input, "snapshot");
            self.create(ctx, "snapshot", &copy, v.clone())?;
            return Ok(self.render(
                ctx,
                "snapshot",
                &json!({"SnapshotId": copy, "Tags": v["Tags"]}),
            ));
        }
        refuse(b, &["OutpostArn"])?;
        let spec = &b["InstanceSpecification"];
        let id = text(spec, "InstanceId");
        let instance = self.need(ctx, "instance", &id)?.body;
        let excluded = strings(spec.get("ExcludeDataVolumeId"));
        let mut out = Vec::new();
        for m in list(&instance["BlockDeviceMappings"]) {
            let volume = m["Ebs"]["VolumeId"].as_str().unwrap_or_default();
            let root = m["DeviceName"] == instance["RootDeviceName"];
            if excluded.iter().any(|v| v == volume) || (root && truthy(&spec["ExcludeBootVolume"]))
            {
                continue;
            }
            let volume = self.need(ctx, "volume", volume)?.body;
            let mut held = if b["CopyTagsFromSource"] == "volume" {
                list(&volume["Tags"])
            } else {
                Vec::new()
            };
            for tag in list(&tags(input, "snapshot")) {
                held.retain(|t| t["Key"] != tag["Key"]);
                held.push(tag);
            }
            out.push(self.snapshot_record_of(
                ctx,
                &volume,
                b["Description"].as_str().unwrap_or_default(),
                json!(held),
            )?);
        }
        Ok(self.render(ctx, "snapshot_set", &json!({ "Snapshots": out })))
    }

    pub(crate) fn profile(&self, ctx: &RequestContext, given: &Value) -> Result<Value, CloudError> {
        let (account, _) = Self::parent(ctx);
        let arn = match (opt(given, "Arn"), opt(given, "Name")) {
            (Some(a), _) if a.contains(":instance-profile/") => a.to_string(),
            (None, Some(n)) => format!("arn:aws:iam::{account}:instance-profile/{n}"),
            _ => return Err(bad("Give the name or ARN of an instance profile")),
        };
        let id = format!("AIPA{}", self.host.ids.alnum(17).to_ascii_uppercase());
        Ok(json!({"Arn": arn, "Id": id}))
    }

    /// The associations of instances with profiles; one is numbered when it is first seen.
    fn associations(&self, ctx: &RequestContext) -> Result<Vec<Value>, CloudError> {
        let mut out = Vec::new();
        for rec in self.all(ctx, "instance") {
            if !rec.body["IamInstanceProfile"].is_object()
                || rec.body["State"]["Name"] == "terminated"
            {
                continue;
            }
            let mut body = rec.body.clone();
            let instance = rec.name.clone();
            if !body["_profileAssociation"].is_string() {
                if body["IamInstanceProfile"]["Id"].is_null() {
                    body["IamInstanceProfile"] = self.profile(ctx, &body["IamInstanceProfile"])?;
                }
                body["_profileAssociation"] = json!(self.id("iip-assoc"));
                self.save(ctx, rec, body.clone())?;
            }
            out.push(json!({
                "AssociationId": body["_profileAssociation"], "InstanceId": instance,
                "IamInstanceProfile": body["IamInstanceProfile"], "State": "associated",
            }));
        }
        Ok(out)
    }

    fn profile_association(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "instance";
        const ASSOCIATION: &str = "iam_instance_profile_association";
        let b = &input.body;
        let current = self.associations(ctx)?;
        if op == "DescribeIamInstanceProfileAssociations" {
            return self.describe(
                ctx,
                input,
                ASSOCIATION,
                "AssociationId",
                "AssociationId",
                "IamInstanceProfileAssociations",
                current,
            );
        }
        let instance = if op == "AssociateIamInstanceProfile" {
            let id = text(b, "InstanceId");
            let rec = self.need(ctx, TY, &id)?;
            if current.iter().any(|a| a["InstanceId"] == id.as_str()) {
                return Err(invalid(
                    "IncorrectState",
                    &format!("{id} already has an instance profile"),
                ));
            }
            if rec.body["State"]["Name"] == "terminated" {
                return Err(invalid("IncorrectState", &format!("{id} is terminated")));
            }
            id
        } else {
            let id = text(b, "AssociationId");
            current
                .iter()
                .find(|a| a["AssociationId"] == id.as_str())
                .map(|a| text(a, "InstanceId"))
                .ok_or_else(|| {
                    invalid(
                        "InvalidAssociationID.NotFound",
                        &format!("The association ID '{id}' does not exist"),
                    )
                })?
        };
        let rec = self.need(ctx, TY, &instance)?;
        let mut body = rec.body.clone();
        let (association, profile, state) = if op == "DisassociateIamInstanceProfile" {
            let held = (
                body["_profileAssociation"].clone(),
                body["IamInstanceProfile"].clone(),
                "disassociating",
            );
            body["IamInstanceProfile"] = Value::Null;
            body["_profileAssociation"] = Value::Null;
            held
        } else {
            let profile = self.profile(ctx, &b["IamInstanceProfile"])?;
            let association = json!(self.id("iip-assoc"));
            body["IamInstanceProfile"] = profile.clone();
            body["_profileAssociation"] = association.clone();
            (association, profile, "associating")
        };
        self.save(ctx, rec, body)?;
        Ok(self.render(
            ctx,
            ASSOCIATION,
            &json!({"IamInstanceProfileAssociation": {
                "AssociationId": association, "InstanceId": instance,
                "IamInstanceProfile": profile, "State": state,
            }}),
        ))
    }

    fn host_instances(&self, ctx: &RequestContext, host: &str) -> Vec<Value> {
        self.all(ctx, "instance")
            .into_iter()
            .filter(|r| {
                r.body["Placement"]["HostId"] == host && r.body["State"]["Name"] != "terminated"
            })
            .map(|r| {
                json!({"InstanceId": r.name, "InstanceType": r.body["InstanceType"], "OwnerId": Self::parent(ctx).0})
            })
            .collect()
    }

    fn dedicated_hosts(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let flag = |k: &str, off: &str| -> Result<String, CloudError> {
            let v = opt(b, k).unwrap_or(off);
            if matches!(v, "on" | "off") {
                Ok(v.to_string())
            } else {
                Err(bad(&format!("{k} must be on or off")))
            }
        };
        match op {
            "AllocateHosts" => {
                refuse(b, &["OutpostArn", "AssetId", "CpuOptions"])?;
                let (kind, family) = (opt(b, "InstanceType"), opt(b, "InstanceFamily"));
                if kind.is_some() == family.is_some() {
                    return Err(bad("Give one of InstanceType and InstanceFamily"));
                }
                let region = Self::region(ctx);
                let az = opt(b, "AvailabilityZone").ok_or_else(|| missing("AvailabilityZone"))?;
                if !az.starts_with(&region) {
                    return Err(bad(&format!("{az} is not a zone of {region}")));
                }
                let quantity = match b.get("Quantity") {
                    Some(v) => number(v)
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| bad("Quantity must be between 1 and 100"))?,
                    None => 1,
                };
                let mut ids = Vec::new();
                for _ in 0..quantity {
                    let id = self.id("h");
                    let mut properties = json!({});
                    if let Some(k) = kind {
                        properties["InstanceType"] = json!(k);
                    }
                    properties["InstanceFamily"] = json!(family.unwrap_or_else(|| kind
                        .and_then(|k| k.split('.').next())
                        .unwrap_or_default()));
                    let body = json!({
                        "HostId": id, "State": "available", "AvailabilityZone": az,
                        "OwnerId": Self::parent(ctx).0, "AllocationTime": self.now(),
                        "AutoPlacement": flag("AutoPlacement", "off")?,
                        "HostRecovery": flag("HostRecovery", "off")?,
                        "HostMaintenance": flag("HostMaintenance", "off")?,
                        "HostProperties": properties, "Tags": tags(input, "dedicated-host"),
                    });
                    self.create(ctx, HOST, &id, body)?;
                    ids.push(id);
                }
                Ok(self.render(ctx, HOST, &json!({ "HostIds": ids })))
            }
            "DescribeHosts" => {
                let items: Vec<Value> = self
                    .views(ctx, HOST)
                    .into_iter()
                    .map(|mut h| {
                        let id = text(&h, "HostId");
                        h["Instances"] = json!(self.host_instances(ctx, &id));
                        h
                    })
                    .collect();
                self.describe(ctx, input, HOST, "HostId", "HostId", "Hosts", items)
            }
            _ => {
                let ids = strings(b.get("HostId"));
                if ids.is_empty() {
                    return Err(missing("HostId"));
                }
                let (mut done, mut failed) = (Vec::new(), Vec::new());
                for id in ids {
                    let fail = |code: &str, message: &str| json!({"ResourceId": id, "Error": {"Code": code, "Message": message}});
                    let Some(rec) = self
                        .get(ctx, HOST, &id)
                        .filter(|r| r.body["State"] == "available")
                    else {
                        failed.push(fail("Client.InvalidHostID.NotFound", "No such host"));
                        continue;
                    };
                    let mut body = rec.body.clone();
                    if op == "ReleaseHosts" {
                        if !self.host_instances(ctx, &id).is_empty() {
                            failed.push(fail(
                                "Client.InvalidHost.Occupied",
                                "The host has instances",
                            ));
                            continue;
                        }
                        body["State"] = json!("released");
                        body["ReleaseTime"] = json!(self.now());
                    } else {
                        for k in ["AutoPlacement", "HostRecovery", "HostMaintenance"] {
                            if opt(b, k).is_some() {
                                body[k] = json!(flag(k, "off")?);
                            }
                        }
                        for k in ["InstanceType", "InstanceFamily"] {
                            if let Some(v) = opt(b, k) {
                                body["HostProperties"] = json!({ k: v });
                            }
                        }
                    }
                    self.save(ctx, rec, body)?;
                    done.push(id);
                }
                Ok(self.render(
                    ctx,
                    HOST,
                    &json!({"Successful": done, "Unsuccessful": failed}),
                ))
            }
        }
    }

    fn carrier_gateway(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "CreateCarrierGateway" => {
                let vpc = text(b, "VpcId");
                self.need(ctx, "vpc", &vpc)?;
                if self
                    .all(ctx, CARRIER)
                    .iter()
                    .any(|c| c.body["VpcId"] == vpc.as_str())
                {
                    return Err(invalid(
                        "Resource.AlreadyAssociated",
                        &format!("{vpc} already has a carrier gateway"),
                    ));
                }
                let id = self.id("cagw");
                let body = json!({
                    "CarrierGatewayId": id, "VpcId": vpc, "State": "available",
                    "OwnerId": Self::parent(ctx).0, "Tags": tags(input, "carrier-gateway"),
                });
                self.create(ctx, CARRIER, &id, body.clone())?;
                Ok(self.render(ctx, CARRIER, &json!({ "CarrierGateway": body })))
            }
            "DeleteCarrierGateway" => {
                let rec = self.need(ctx, CARRIER, &text(b, "CarrierGatewayId"))?;
                self.remove(ctx, &rec, CARRIER);
                let mut body = rec.body;
                body["State"] = json!("deleted");
                Ok(self.render(ctx, CARRIER, &json!({ "CarrierGateway": body })))
            }
            _ => self.describe(
                ctx,
                input,
                CARRIER,
                "CarrierGatewayId",
                "CarrierGatewayId",
                "CarrierGateways",
                self.views(ctx, CARRIER),
            ),
        }
    }

    fn reserved_instances(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let region = Self::region(ctx);
        match op {
            "DescribeReservedInstances" => {
                let class = opt(b, "OfferingClass");
                let kind = opt(b, "OfferingType");
                let items = self
                    .views(ctx, RESERVED)
                    .into_iter()
                    .filter(|r| class.is_none_or(|c| r["OfferingClass"] == c))
                    .filter(|r| kind.is_none_or(|c| r["OfferingType"] == c))
                    .collect();
                self.describe(
                    ctx,
                    input,
                    RESERVED,
                    "ReservedInstancesId",
                    "ReservedInstancesId",
                    "ReservedInstances",
                    items,
                )
            }
            "DescribeReservedInstancesOfferings" => {
                refuse(b, &["AvailabilityZone", "AvailabilityZoneId"])?;
                let ids = strings(b.get("ReservedInstancesOfferingId"));
                let f = filters(input);
                let wanted = [
                    "InstanceType",
                    "OfferingClass",
                    "OfferingType",
                    "ProductDescription",
                    "InstanceTenancy",
                ];
                let max = number(&b["MaxDuration"]);
                let min = number(&b["MinDuration"]);
                let items: Vec<Value> = offerings(&region)
                    .into_iter()
                    .filter(|o| {
                        ids.is_empty()
                            || ids
                                .iter()
                                .any(|i| o["ReservedInstancesOfferingId"] == i.as_str())
                    })
                    .filter(|o| wanted.iter().all(|k| opt(b, k).is_none_or(|v| o[*k] == v)))
                    .filter(|o| {
                        let d = o["Duration"].as_i64().unwrap_or(0);
                        max.is_none_or(|m| d <= m) && min.is_none_or(|m| d >= m)
                    })
                    .filter(|o| matches(o, &f))
                    .collect();
                Ok(self.render(
                    ctx,
                    RESERVED,
                    &page(input, "ReservedInstancesOfferings", items)?,
                ))
            }
            _ => {
                refuse(b, &["PurchaseTime", "LimitPrice"])?;
                let wanted = text(b, "ReservedInstancesOfferingId");
                let count = number(&b["InstanceCount"])
                    .filter(|n| (1..=20).contains(n))
                    .ok_or_else(|| bad("InstanceCount must be between 1 and 20"))?;
                let mut body = offerings(&region)
                    .into_iter()
                    .find(|o| o["ReservedInstancesOfferingId"] == wanted.as_str())
                    .ok_or_else(|| {
                        invalid(
                            "InvalidReservedInstancesOfferingId",
                            &format!("{wanted} is not an offering"),
                        )
                    })?;
                let id = self.host.ids.uuid().to_string();
                let start = self.host.clock.now();
                let seconds = body["Duration"].as_i64().unwrap_or(0);
                let end = start + time::Duration::seconds(seconds);
                let format = &time::format_description::well_known::Rfc3339;
                if let Some(o) = body.as_object_mut() {
                    o.remove("ReservedInstancesOfferingId");
                    o.remove("Marketplace");
                }
                body["ReservedInstancesId"] = json!(id);
                body["InstanceCount"] = json!(count);
                body["State"] = json!("active");
                body["Start"] = json!(start.format(format).unwrap_or_default());
                body["End"] = json!(end.format(format).unwrap_or_default());
                body["Tags"] = json!([]);
                self.create(ctx, RESERVED, &id, body)?;
                Ok(self.render(ctx, RESERVED, &json!({ "ReservedInstancesId": id })))
            }
        }
    }

    fn instance_call(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "instance";
        const SETTING: &str = "instance_setting";
        let b = &input.body;
        if op.ends_with("onitorInstances") {
            let ids = strings(b.get("InstanceId"));
            if ids.is_empty() {
                return Err(missing("InstanceId"));
            }
            let mut found = Vec::new();
            for id in ids {
                let rec = self.need(ctx, TY, &id)?;
                found.push((id, rec));
            }
            let on = op == "MonitorInstances";
            let mut out = Vec::new();
            for (id, rec) in found {
                let mut body = rec.body.clone();
                body["Monitoring"] = json!({"State": if on { "enabled" } else { "disabled" }});
                self.save(ctx, rec, body)?;
                out.push(json!({"InstanceId": id, "Monitoring": {"State": if on { "pending" } else { "disabling" }}}));
            }
            return Ok(self.render(ctx, SETTING, &json!({ "InstanceMonitorings": out })));
        }
        let id = text(b, "InstanceId");
        let rec = self.need(ctx, TY, &id)?;
        let out = match op {
            // No machine runs, so there is no output, password or UEFI store.
            "GetConsoleOutput" => json!({"InstanceId": id, "Timestamp": self.now()}),
            "GetPasswordData" => {
                json!({"InstanceId": id, "Timestamp": self.now(), "PasswordData": ""})
            }
            "GetInstanceUefiData" => json!({"InstanceId": id}),
            "GetLaunchTemplateData" => {
                let i = &rec.body;
                let groups: Vec<Value> = list(&i["SecurityGroups"])
                    .into_iter()
                    .map(|g| g["GroupId"].clone())
                    .collect();
                let mut data = json!({
                    "ImageId": i["ImageId"], "InstanceType": i["InstanceType"],
                    "EbsOptimized": i["EbsOptimized"], "SecurityGroupIds": groups,
                    "Monitoring": {"Enabled": i["Monitoring"]["State"] == "enabled"},
                    "DisableApiTermination": i["_disableApiTermination"],
                    "DisableApiStop": i["_disableApiStop"],
                    "InstanceInitiatedShutdownBehavior": i["_instanceInitiatedShutdownBehavior"],
                    "MetadataOptions": i["MetadataOptions"],
                    "Placement": {"AvailabilityZone": i["Placement"]["AvailabilityZone"], "Tenancy": i["Placement"]["Tenancy"]},
                });
                for (k, v) in [("KeyName", &i["KeyName"]), ("UserData", &i["_userData"])] {
                    if !v.is_null() {
                        data[k] = v.clone();
                    }
                }
                json!({ "LaunchTemplateData": data })
            }
            _ => {
                if rec.body["State"]["Name"] == "terminated" {
                    return Err(invalid(
                        "IncorrectInstanceState",
                        &format!("The instance '{id}' is terminated"),
                    ));
                }
                let mut body = rec.body.clone();
                let mut changed = false;
                for (k, allowed) in [
                    ("HttpTokens", &["optional", "required"][..]),
                    ("HttpEndpoint", &["disabled", "enabled"]),
                    ("HttpProtocolIpv6", &["disabled", "enabled"]),
                    ("InstanceMetadataTags", &["disabled", "enabled"]),
                ] {
                    if let Some(v) = opt(b, k) {
                        if !allowed.contains(&v) {
                            return Err(bad(&format!("Invalid value for {k}")));
                        }
                        body["MetadataOptions"][k] = json!(v);
                        changed = true;
                    }
                }
                if let Some(v) = b.get("HttpPutResponseHopLimit") {
                    let hops = number(v)
                        .filter(|n| (1..=64).contains(n))
                        .ok_or_else(|| bad("HttpPutResponseHopLimit must be between 1 and 64"))?;
                    body["MetadataOptions"]["HttpPutResponseHopLimit"] = json!(hops);
                    changed = true;
                }
                if !changed {
                    return Err(missing("HttpTokens"));
                }
                let mut options = body["MetadataOptions"].clone();
                self.save(ctx, rec, body)?;
                options["State"] = json!("pending");
                json!({"InstanceId": id, "InstanceMetadataOptions": options})
            }
        };
        let ty = if op == "GetLaunchTemplateData" {
            "launch_template"
        } else {
            SETTING
        };
        Ok(self.render(ctx, ty, &out))
    }

    fn group_of(&self, ctx: &RequestContext, b: &Value) -> Result<CrudRecord, CloudError> {
        if let Some(id) = opt(b, "GroupId") {
            return self.need(ctx, "security_group", id);
        }
        let name = opt(b, "GroupName").ok_or_else(|| missing("GroupId"))?;
        self.all(ctx, "security_group")
            .into_iter()
            .find(|g| g.body["GroupName"] == name)
            .ok_or_else(|| {
                invalid(
                    "InvalidGroup.NotFound",
                    &format!("The security group '{name}' does not exist"),
                )
            })
    }

    fn rule_change(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const RULE: &str = "security_group_rule";
        let b = &input.body;
        let group = self.group_of(ctx, b)?;
        let rules = self.rules(ctx, &group)?;
        let find = |id: &str| {
            rules.iter().find(|r| r.name == id).cloned().ok_or_else(|| {
                invalid(
                    "InvalidSecurityGroupRuleId.NotFound",
                    &format!("The security group rule '{id}' does not exist"),
                )
            })
        };
        // Every change is worked out before any is saved.
        let mut changes: Vec<(CrudRecord, Value)> = Vec::new();
        if op == "ModifySecurityGroupRules" {
            for update in list(&b["SecurityGroupRule"]) {
                let rec = find(update["SecurityGroupRuleId"].as_str().unwrap_or_default())?;
                let given = &update["SecurityGroupRule"];
                let sources: Vec<&str> =
                    ["CidrIpv4", "CidrIpv6", "PrefixListId", "ReferencedGroupId"]
                        .into_iter()
                        .filter(|k| opt(given, k).is_some())
                        .collect();
                let [source] = sources[..] else {
                    return Err(bad("A rule names exactly one source"));
                };
                let protocol = opt(given, "IpProtocol").ok_or_else(|| missing("IpProtocol"))?;
                let port = |k: &str| {
                    if protocol == "-1" {
                        -1
                    } else {
                        number(&given[k]).unwrap_or(-1)
                    }
                };
                let mut body = json!({
                    "SecurityGroupRuleId": rec.name, "GroupId": rec.body["GroupId"],
                    "GroupOwnerId": rec.body["GroupOwnerId"], "IsEgress": rec.body["IsEgress"],
                    "IpProtocol": protocol, "FromPort": port("FromPort"), "ToPort": port("ToPort"),
                    "Tags": rec.body["Tags"],
                });
                let value = text(given, source);
                if source == "ReferencedGroupId" {
                    body["ReferencedGroupInfo"] =
                        json!({"GroupId": value, "UserId": rec.body["GroupOwnerId"]});
                } else {
                    body[source] = json!(value);
                }
                if let Some(d) = opt(given, "Description") {
                    body["Description"] = json!(d);
                }
                changes.push((rec, body));
            }
        } else {
            let egress = op.ends_with("Egress");
            let describe = |rec: &CrudRecord, d: &Value| {
                let mut body = rec.body.clone();
                if let Some(o) = body.as_object_mut() {
                    match d.as_str() {
                        Some(d) if !d.is_empty() => o.insert("Description".into(), json!(d)),
                        _ => o.remove("Description"),
                    };
                }
                body
            };
            for d in list(&b["SecurityGroupRuleDescription"]) {
                let rec = find(d["SecurityGroupRuleId"].as_str().unwrap_or_default())?;
                if rec.body["IsEgress"] != egress {
                    return Err(bad("The rule is of the other direction"));
                }
                let body = describe(&rec, &d["Description"]);
                changes.push((rec, body));
            }
            let owner = group.body["OwnerId"].clone();
            for perm in list(&b["IpPermissions"]) {
                for wanted in Self::split(&group.name, &owner, egress, &perm) {
                    let rec = rules
                        .iter()
                        .find(|r| Self::same_rule(&r.body, &wanted))
                        .ok_or_else(|| {
                            invalid(
                                "InvalidPermission.NotFound",
                                "The specified rule does not exist in this security group.",
                            )
                        })?;
                    let body = describe(rec, &wanted["Description"]);
                    changes.push((rec.clone(), body));
                }
            }
        }
        if changes.is_empty() {
            return Err(missing("SecurityGroupRule"));
        }
        for (rec, body) in changes {
            self.save(ctx, rec, body)?;
        }
        self.rebuild(ctx, group)?;
        Ok(self.render(ctx, RULE, &json!({"Return": true})))
    }

    fn replace_route_table_association(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        const TY: &str = "route_table";
        let b = &input.body;
        let id = text(b, "AssociationId");
        let target = self.need(ctx, TY, &text(b, "RouteTableId"))?;
        let (old, mut association) = self
            .all(ctx, TY)
            .into_iter()
            .find_map(|r| {
                list(&r.body["Associations"])
                    .into_iter()
                    .find(|a| a["RouteTableAssociationId"] == id.as_str())
                    .map(|a| (r, a))
            })
            .ok_or_else(|| {
                invalid(
                    "InvalidAssociationID.NotFound",
                    &format!("The association ID '{id}' does not exist"),
                )
            })?;
        if old.body["VpcId"] != target.body["VpcId"] {
            return Err(bad("The route table belongs to another VPC"));
        }
        let new = self.id("rtbassoc");
        association["RouteTableAssociationId"] = json!(new);
        association["RouteTableId"] = json!(target.name);
        let mut body = old.body.clone();
        let mut held = list(&body["Associations"]);
        held.retain(|a| a["RouteTableAssociationId"] != id.as_str());
        body["Associations"] = json!(held);
        self.save(ctx, old, body)?;
        let target = self.need(ctx, TY, &target.name)?;
        let mut body = target.body.clone();
        let mut held = list(&body["Associations"]);
        held.push(association);
        body["Associations"] = json!(held);
        self.save(ctx, target, body)?;
        Ok(self.render(
            ctx,
            TY,
            &json!({"NewAssociationId": new, "AssociationState": {"State": "associated"}}),
        ))
    }

    pub(crate) fn misc(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        match op {
            "GetEbsEncryptionByDefault"
            | "EnableEbsEncryptionByDefault"
            | "DisableEbsEncryptionByDefault"
            | "ModifyEbsDefaultKmsKeyId" => self.ebs_settings(ctx, op, input),
            "DescribeSnapshotAttribute" | "ModifySnapshotAttribute" | "ResetSnapshotAttribute" => {
                self.snapshot_attribute(ctx, op, input)
            }
            "CopySnapshot" | "CreateSnapshots" => self.copy_or_create_snapshots(ctx, op, input),
            "AssociateIamInstanceProfile"
            | "DisassociateIamInstanceProfile"
            | "ReplaceIamInstanceProfileAssociation"
            | "DescribeIamInstanceProfileAssociations" => self.profile_association(ctx, op, input),
            "AllocateHosts" | "DescribeHosts" | "ModifyHosts" | "ReleaseHosts" => {
                self.dedicated_hosts(ctx, op, input)
            }
            "CreateCarrierGateway" | "DeleteCarrierGateway" | "DescribeCarrierGateways" => {
                self.carrier_gateway(ctx, op, input)
            }
            "DescribeReservedInstances"
            | "DescribeReservedInstancesOfferings"
            | "PurchaseReservedInstancesOffering" => self.reserved_instances(ctx, op, input),
            "GetConsoleOutput"
            | "GetPasswordData"
            | "GetInstanceUefiData"
            | "GetLaunchTemplateData"
            | "ModifyInstanceMetadataOptions"
            | "MonitorInstances"
            | "UnmonitorInstances" => self.instance_call(ctx, op, input),
            "ModifySecurityGroupRules"
            | "UpdateSecurityGroupRuleDescriptionsIngress"
            | "UpdateSecurityGroupRuleDescriptionsEgress" => self.rule_change(ctx, op, input),
            "ReplaceRouteTableAssociation" => self.replace_route_table_association(ctx, input),
            "ModifyVolumeAttribute" | "EnableVolumeIO" => {
                let rec = self.need(ctx, "volume", &text(b, "VolumeId"))?;
                if op == "ModifyVolumeAttribute" {
                    let on = b["AutoEnableIO"]
                        .get("Value")
                        .ok_or_else(|| missing("AutoEnableIO"))?;
                    let mut body = rec.body.clone();
                    body["_autoEnableIO"] = json!(truthy(on));
                    self.save(ctx, rec, body)?;
                }
                Ok(self.render(ctx, "volume", &json!({"Return": true})))
            }
            "ResetImageAttribute" => {
                if text(b, "Attribute") != "launchPermission" {
                    return Err(bad("Only launchPermission can be reset"));
                }
                let id = text(b, "ImageId");
                let mut image = self.registered_image(ctx, &id).ok_or_else(|| {
                    invalid(
                        "InvalidAMIID.NotFound",
                        &format!("The image id '[{id}]' does not exist"),
                    )
                })?;
                image["_launch"] = json!([]);
                image["Public"] = json!(false);
                self.put_image(ctx, &image)?;
                Ok(self.render(ctx, "image", &json!({"Return": true})))
            }
            "ResetNetworkInterfaceAttribute" => {
                const TY: &str = "network_interface";
                let rec = self.need(ctx, TY, &text(b, "NetworkInterfaceId"))?;
                if b.get("SourceDestCheck").is_none() {
                    return Err(missing("SourceDestCheck"));
                }
                let instance = rec.body["Attachment"]["InstanceId"]
                    .as_str()
                    .map(str::to_string);
                let eni = rec.name.clone();
                let mut body = rec.body.clone();
                body["SourceDestCheck"] = json!(true);
                self.save(ctx, rec, body)?;
                if let Some(i) = instance {
                    self.mirror(ctx, &i, &eni)?;
                }
                Ok(self.render(ctx, TY, &json!({"Return": true})))
            }
            "GetSecurityGroupsForVpc" => {
                let vpc = text(b, "VpcId");
                self.need(ctx, "vpc", &vpc)?;
                let f = filters(input);
                let items: Vec<Value> = self
                    .all(ctx, "security_group")
                    .into_iter()
                    .filter(|g| g.body["VpcId"] == vpc.as_str())
                    .map(|g| {
                        json!({
                            "GroupId": g.name, "GroupName": g.body["GroupName"],
                            "Description": g.body["GroupDescription"].as_str().or(g.body["Description"].as_str()),
                            "OwnerId": g.body["OwnerId"], "PrimaryVpcId": vpc, "Tags": g.body["Tags"],
                        })
                    })
                    .filter(|g| matches(g, &f))
                    .collect();
                Ok(self.render(
                    ctx,
                    "security_group",
                    &page(input, "SecurityGroupForVpcs", items)?,
                ))
            }
            "GetManagedResourceVisibility" => Ok(self.render(
                ctx,
                EBS,
                &json!({"Visibility": {"DefaultVisibility": "visible"}}),
            )),
            "DescribeVpcClassicLink" | "DescribeVpcClassicLinkDnsSupport" => {
                let field = if op.ends_with("DnsSupport") {
                    "ClassicLinkDnsSupported"
                } else {
                    "ClassicLinkEnabled"
                };
                let ids = if op.ends_with("DnsSupport") {
                    strings(b.get("VpcIds"))
                } else {
                    strings(b.get("VpcId"))
                };
                for id in &ids {
                    self.need(ctx, "vpc", id)?;
                }
                let items: Vec<Value> = self
                    .all(ctx, "vpc")
                    .into_iter()
                    .filter(|v| ids.is_empty() || ids.contains(&v.name))
                    .map(|v| json!({"VpcId": v.name, field: false, "Tags": v.body["Tags"]}))
                    .collect();
                Ok(self.render(ctx, "vpc", &json!({ "Vpcs": items })))
            }
            _ => Err(unsupported(
                "EC2-Classic is retired, so ClassicLink cannot be enabled or disabled",
            )),
        }
    }

    /// A copy of a record in another account or region of the sandbox.
    pub(crate) fn create_at(
        &self,
        ctx: &RequestContext,
        ty: &str,
        parent: &str,
        id: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        let target = CrudTarget {
            id: format!("{parent}/{id}"),
            name: id.to_string(),
            parent: parent.to_string(),
        };
        self.generic
            .engine()
            .create(&ctx.sandbox, ty, &target, body)
            .map(|_| ())
    }
}
