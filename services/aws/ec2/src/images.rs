//! Machine images: the public catalog and the images an account registers. An image is a
//! record of block device mappings onto snapshots; it holds no data.

use crate::{filters, invalid, matches, strings, Ec2};
use mcle_cloud_aws::amis;
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

fn items(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        v @ Value::Object(_) => vec![v.clone()],
        _ => vec![],
    }
}

fn truthy(v: &Value) -> bool {
    v.as_bool().unwrap_or(v == "true")
}

fn not_found(id: &str) -> CloudError {
    invalid(
        "InvalidAMIID.NotFound",
        &format!("The image id '[{id}]' does not exist"),
    )
}

fn view(mut image: Value) -> Value {
    if let Some(o) = image.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    image
}

/// EC2 filter names that do not spell the member they test.
fn filter_name(name: String) -> String {
    match name.as_str() {
        "is-public" => "public".into(),
        "owner-alias" => "image-owner-alias".into(),
        n => match n.strip_prefix("block-device-mapping.") {
            Some(f) if f != "device-name" => format!("block-device-mapping.ebs.{f}"),
            _ => name,
        },
    }
}

impl Ec2 {
    pub(crate) fn registered_image(&self, ctx: &RequestContext, id: &str) -> Option<Value> {
        amis::store(&self.host).get(&ctx.sandbox, &format!("{}/{id}", Self::parent(ctx).1))
    }

    /// Own images of this account and region.
    pub(crate) fn own_images(&self, ctx: &RequestContext) -> Vec<Value> {
        let prefix = format!("{}/", Self::parent(ctx).1);
        let mut all = amis::store(&self.host).list(&ctx.sandbox, &prefix);
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all.into_iter().map(|(_, v)| v).collect()
    }

    fn region(ctx: &RequestContext) -> String {
        let parent = Self::parent(ctx).1;
        parent.rsplit('/').next().unwrap_or("us-east-1").to_string()
    }

    /// The image `id` names, if MCLE knows it.
    pub(crate) fn image_of(&self, ctx: &RequestContext, id: &str) -> Option<Value> {
        amis::store(&self.host)
            .get(&ctx.sandbox, &format!("{}/{id}", Self::parent(ctx).1))
            .or_else(|| {
                amis::public_images(&Self::region(ctx))
                    .into_iter()
                    .find(|i| i["ImageId"] == id)
            })
    }

    /// The registered image that maps `snapshot`.
    pub(crate) fn image_using(&self, ctx: &RequestContext, snapshot: &str) -> Option<String> {
        self.own_images(ctx)
            .into_iter()
            .find(|i| {
                items(&i["BlockDeviceMappings"])
                    .iter()
                    .any(|m| m["Ebs"]["SnapshotId"] == snapshot)
            })
            .and_then(|i| i["ImageId"].as_str().map(str::to_string))
    }

    pub(crate) fn put_image(&self, ctx: &RequestContext, image: &Value) -> Result<(), CloudError> {
        let id = image["ImageId"].as_str().unwrap_or_default();
        amis::store(&self.host)
            .put(
                &ctx.sandbox,
                &format!("{}/{id}", Self::parent(ctx).1),
                image,
            )
            .map_err(|e| CloudError::internal(e.to_string()))
    }

    fn own(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        amis::store(&self.host)
            .get(&ctx.sandbox, &format!("{}/{id}", Self::parent(ctx).1))
            .ok_or_else(|| match self.image_of(ctx, id) {
                Some(_) => invalid("AuthFailure", &format!("Not authorized for image: {id}")),
                None => not_found(id),
            })
    }

    fn check_name(&self, ctx: &RequestContext, name: &str) -> Result<(), CloudError> {
        let ok = |c: char| c.is_ascii_alphanumeric() || "()[] ./-'@_".contains(c);
        if !(3..=128).contains(&name.len()) || !name.chars().all(ok) {
            return Err(invalid(
                "InvalidAMIName.Malformed",
                &format!("AMI name '{name}' is not valid"),
            ));
        }
        if self.own_images(ctx).iter().any(|i| i["Name"] == name) {
            return Err(invalid(
                "InvalidAMIName.Duplicate",
                &format!("AMI name {name} is already in use by another AMI"),
            ));
        }
        Ok(())
    }

    /// A new registered image with what every one of them has.
    fn new_image(&self, ctx: &RequestContext, input: &OpInput, name: &str) -> Value {
        let account = Self::parent(ctx).0;
        let id = self.id("ami");
        json!({
            "ImageId": id, "Name": name, "OwnerId": account, "State": "available", "Public": false,
            "ImageLocation": format!("{account}/{name}"), "ImageType": "machine",
            "Architecture": "x86_64", "RootDeviceType": "ebs", "RootDeviceName": "/dev/xvda",
            "VirtualizationType": "hvm", "Hypervisor": "xen", "EnaSupport": true,
            "CreationDate": self.now(), "PlatformDetails": "Linux/UNIX",
            "UsageOperation": "RunInstances", "BlockDeviceMappings": [],
            "Description": input.body["Description"].as_str().unwrap_or_default(),
            "Tags": Self::tags_for(input, "image"),
        })
    }

    /// A snapshot record for an image to map.
    fn image_snapshot(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        volume: &Value,
        description: &str,
    ) -> Result<String, CloudError> {
        let id = self.id("snap");
        let mut v = json!({
            "SnapshotId": id, "VolumeId": volume["VolumeId"], "VolumeSize": volume["Size"],
            "State": "completed", "Progress": "100%", "StartTime": self.now(),
            "OwnerId": Self::parent(ctx).0, "Description": description,
            "Encrypted": volume["Encrypted"].as_bool().unwrap_or(false),
            "StorageTier": "standard", "Tags": Self::tags_for(input, "snapshot"),
        });
        if let Some(k) = volume.get("KmsKeyId") {
            v["KmsKeyId"] = k.clone();
        }
        self.create(ctx, "snapshot", &id, v)?;
        Ok(id)
    }

    fn create_image(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let b = &input.body;
        let name = b["Name"].as_str().unwrap_or_default();
        let instance = self
            .need(
                ctx,
                "instance",
                b["InstanceId"].as_str().unwrap_or_default(),
            )?
            .body;
        if instance.pointer("/State/Name") == Some(&json!("terminated")) {
            return Err(invalid(
                "IncorrectState",
                "The instance is not in a state from which an image can be created",
            ));
        }
        self.check_name(ctx, name)?;
        let mut image = self.new_image(ctx, input, name);
        for k in [
            "Architecture",
            "RootDeviceName",
            "PlatformDetails",
            "UsageOperation",
        ] {
            image[k] = instance[k].clone();
        }
        let asked = items(&b["BlockDeviceMapping"]);
        let mut mapped = Vec::new();
        for m in items(&instance["BlockDeviceMappings"]) {
            let device = m["DeviceName"].clone();
            let change = asked.iter().find(|a| a["DeviceName"] == device);
            if change.is_some_and(|c| c.get("NoDevice").is_some_and(|v| !v.is_null())) {
                continue;
            }
            let Some(volume) = m
                .pointer("/Ebs/VolumeId")
                .and_then(Value::as_str)
                .and_then(|v| self.get(ctx, "volume", v))
            else {
                continue;
            };
            let v = volume.body;
            let snapshot = self.image_snapshot(
                ctx,
                input,
                &v,
                &format!(
                    "Created by CreateImage for {}",
                    image["ImageId"].as_str().unwrap_or_default()
                ),
            )?;
            let mut ebs = json!({
                "SnapshotId": snapshot, "VolumeSize": v["Size"], "VolumeType": v["VolumeType"],
                "DeleteOnTermination": m["Ebs"]["DeleteOnTermination"], "Encrypted": v["Encrypted"],
            });
            if let (Some(into), Some(from)) = (
                ebs.as_object_mut(),
                change.and_then(|c| c["Ebs"].as_object()),
            ) {
                into.extend(from.clone());
            }
            mapped.push(json!({"DeviceName": device, "Ebs": ebs}));
        }
        // Mappings for devices the instance does not have are added as given.
        for a in asked {
            let known = items(&instance["BlockDeviceMappings"])
                .iter()
                .any(|m| m["DeviceName"] == a["DeviceName"]);
            if !known && a.get("NoDevice").is_none_or(Value::is_null) {
                mapped.push(a);
            }
        }
        image["BlockDeviceMappings"] = json!(mapped);
        if instance["PlatformDetails"] == "Windows" {
            image["Platform"] = json!("windows");
        }
        image["_source"] = b["InstanceId"].clone();
        self.put_image(ctx, &image)?;
        Ok(image["ImageId"].as_str().unwrap_or_default().to_string())
    }

    fn register_image(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let b = &input.body;
        // Terraform sends an empty location with every registration.
        if b["ImageLocation"].as_str().is_some_and(|l| !l.is_empty()) {
            return Err(invalid(
                "InvalidParameterValue",
                "MCLE registers EBS-backed images only; ImageLocation is not supported",
            ));
        }
        let name = b["Name"].as_str().unwrap_or_default();
        self.check_name(ctx, name)?;
        let mut image = self.new_image(ctx, input, name);
        for k in [
            "Architecture",
            "RootDeviceName",
            "VirtualizationType",
            "BootMode",
            "ImdsSupport",
            "SriovNetSupport",
        ] {
            if let Some(v) = b.get(k) {
                image[k] = v.clone();
            }
        }
        if let Some(v) = b.get("EnaSupport") {
            image["EnaSupport"] = json!(truthy(v));
        }
        let mut mapped = items(&b["BlockDeviceMapping"]);
        let root = image["RootDeviceName"].clone();
        if !mapped
            .iter()
            .any(|m| m["DeviceName"] == root && m["Ebs"]["SnapshotId"].is_string())
        {
            return Err(invalid(
                "InvalidBlockDeviceMapping",
                "The root device needs a mapping onto a snapshot",
            ));
        }
        for m in &mut mapped {
            let Some(id) = m["Ebs"]["SnapshotId"].as_str().map(str::to_string) else {
                continue;
            };
            let snapshot = self.get(ctx, "snapshot", &id).ok_or_else(|| {
                invalid(
                    "InvalidSnapshot.NotFound",
                    &format!("The snapshot '{id}' does not exist."),
                )
            })?;
            if m["Ebs"]["VolumeSize"].is_null() {
                m["Ebs"]["VolumeSize"] = snapshot.body["VolumeSize"].clone();
            }
        }
        image["BlockDeviceMappings"] = json!(mapped);
        self.put_image(ctx, &image)?;
        Ok(image["ImageId"].as_str().unwrap_or_default().to_string())
    }

    fn copy_image(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let b = &input.body;
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        let (account, _) = Self::parent(ctx);
        let (source, from, name) = (s("SourceImageId"), s("SourceRegion"), s("Name"));
        let found = amis::store(&self.host)
            .get(&ctx.sandbox, &format!("{account}/{from}/{source}"))
            .or_else(|| {
                amis::public_images(&from)
                    .into_iter()
                    .find(|i| i["ImageId"] == source.as_str())
            })
            .ok_or_else(|| not_found(&source))?;
        self.check_name(ctx, &name)?;
        let mut image = self.new_image(ctx, input, &name);
        for k in [
            "Architecture",
            "RootDeviceName",
            "VirtualizationType",
            "PlatformDetails",
            "UsageOperation",
            "Platform",
            "EnaSupport",
        ] {
            if let Some(v) = found.get(k) {
                image[k] = v.clone();
            }
        }
        if truthy(&b["CopyImageTags"]) {
            let mut tags = items(&found["Tags"]);
            tags.extend(items(&image["Tags"]));
            image["Tags"] = json!(tags);
        }
        let mut mapped = items(&found["BlockDeviceMappings"]);
        for m in &mut mapped {
            if m["Ebs"].is_null() {
                continue;
            }
            if truthy(&b["Encrypted"]) {
                m["Ebs"]["Encrypted"] = json!(true);
            }
            let volume = json!({
                "Size": m["Ebs"]["VolumeSize"], "Encrypted": m["Ebs"]["Encrypted"],
            });
            m["Ebs"]["SnapshotId"] = json!(self.image_snapshot(
                ctx,
                input,
                &volume,
                &format!("Copied for {name} from {source}"),
            )?);
        }
        image["BlockDeviceMappings"] = json!(mapped);
        self.put_image(ctx, &image)?;
        Ok(image["ImageId"].as_str().unwrap_or_default().to_string())
    }

    fn describe_images(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let (account, _) = Self::parent(ctx);
        let ids = strings(b.get("ImageId"));
        let owners = strings(b.get("Owner"));
        let users = strings(b.get("ExecutableBy"));
        let mut all = self.own_images(ctx);
        all.extend(amis::public_images(&Self::region(ctx)));
        for id in &ids {
            if !all.iter().any(|i| i["ImageId"] == id.as_str()) {
                return Err(not_found(id));
            }
        }
        let owned_by = |i: &Value| {
            owners.is_empty()
                || owners.iter().any(|o| match o.as_str() {
                    "self" => i["OwnerId"] == account.as_str(),
                    "amazon" => i["ImageOwnerAlias"] == "amazon",
                    o => i["OwnerId"] == o,
                })
        };
        let launchable = |i: &Value| {
            users.is_empty()
                || users.iter().any(|u| {
                    let listed = |field: &str, want: &str| {
                        items(&i["_launch"]).iter().any(|p| p[field] == want)
                    };
                    match u.as_str() {
                        "all" => i["Public"] == true,
                        "self" => listed("UserId", &account),
                        u => listed("UserId", u),
                    }
                })
        };
        let now = self.host.clock.now();
        let deprecated = |i: &Value| {
            i["DeprecationTime"]
                .as_str()
                .and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok())
                .is_some_and(|t| t <= now)
        };
        // Deprecated images of others are listed only when asked for.
        let hidden = |i: &Value| {
            deprecated(i)
                && !truthy(&b["IncludeDeprecated"])
                && ids.is_empty()
                && i["OwnerId"] != account.as_str()
        };
        let mut f = filters(input);
        for (name, _) in &mut f {
            *name = filter_name(std::mem::take(name));
        }
        let found: Vec<Value> = all
            .into_iter()
            .filter(|i| ids.is_empty() || ids.iter().any(|x| i["ImageId"] == x.as_str()))
            .filter(|i| owned_by(i) && launchable(i) && !hidden(i))
            .filter(|i| matches(i, &f))
            .map(view)
            .collect();
        Ok(json!({ "Images": found }))
    }

    fn image_attribute(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.body["ImageId"].as_str().unwrap_or_default();
        let image = self.own(ctx, id)?;
        let attribute = input.body["Attribute"].as_str().unwrap_or_default();
        let value = |k: &str| match image.get(k) {
            Some(v) => json!({ "Value": v }),
            None => json!({}),
        };
        let (key, v) = match attribute {
            "description" => ("Description", value("Description")),
            "imdsSupport" => ("ImdsSupport", value("ImdsSupport")),
            "bootMode" => ("BootMode", value("BootMode")),
            "sriovNetSupport" => ("SriovNetSupport", value("SriovNetSupport")),
            "kernel" => ("KernelId", json!({})),
            "ramdisk" => ("RamdiskId", json!({})),
            "launchPermission" => ("LaunchPermissions", json!(items(&image["_launch"]))),
            "blockDeviceMapping" => ("BlockDeviceMappings", image["BlockDeviceMappings"].clone()),
            "productCodes" => ("ProductCodes", json!([])),
            other => {
                return Err(invalid(
                    "InvalidParameterValue",
                    &format!("MCLE does not support the image attribute '{other}'"),
                ))
            }
        };
        Ok(json!({"ImageId": id, key: v}))
    }

    fn modify_image_attribute(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let b = &input.body;
        let mut image = self.own(ctx, b["ImageId"].as_str().unwrap_or_default())?;
        if !b["OrganizationArn"].is_null() || !b["OrganizationalUnitArn"].is_null() {
            return Err(invalid(
                "InvalidParameterValue",
                "MCLE does not share images with organizations",
            ));
        }
        let (mut add, mut remove) = (
            items(&b["LaunchPermission"]["Add"]),
            items(&b["LaunchPermission"]["Remove"]),
        );
        // The older form: an operation over lists of users and groups.
        if let Some(op) = b["OperationType"].as_str() {
            let mut named: Vec<Value> = strings(b.get("UserId"))
                .into_iter()
                .map(|u| json!({ "UserId": u }))
                .collect();
            named.extend(
                strings(b.get("UserGroup"))
                    .into_iter()
                    .map(|g| json!({ "Group": g })),
            );
            if op == "add" {
                add.extend(named);
            } else {
                remove.extend(named);
            }
        }
        let mut changed = false;
        if !add.is_empty() || !remove.is_empty() {
            let mut now = items(&image["_launch"]);
            now.retain(|p| !remove.contains(p) && !add.contains(p));
            now.extend(add);
            image["Public"] = json!(now.iter().any(|p| p["Group"] == "all"));
            image["_launch"] = json!(now);
            changed = true;
        }
        for k in ["Description", "ImdsSupport"] {
            if let Some(v) = b[k]["Value"].as_str() {
                image[k] = json!(v);
                changed = true;
            }
        }
        if !changed {
            return Err(invalid(
                "InvalidParameterCombination",
                "MCLE modifies launch permissions, the description and imdsSupport",
            ));
        }
        self.put_image(ctx, &image)
    }

    pub(crate) fn image(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let id = b["ImageId"].as_str().unwrap_or_default();
        let ok = json!({"Return": true});
        let out = match op {
            "DescribeImages" => self.describe_images(ctx, input)?,
            "CreateImage" => json!({"ImageId": self.create_image(ctx, input)?}),
            "RegisterImage" => json!({"ImageId": self.register_image(ctx, input)?}),
            "CopyImage" => json!({"ImageId": self.copy_image(ctx, input)?}),
            "DeregisterImage" => {
                let image = self.own(ctx, id)?;
                amis::store(&self.host)
                    .delete(&ctx.sandbox, &format!("{}/{id}", Self::parent(ctx).1));
                if truthy(&b["DeleteAssociatedSnapshots"]) {
                    for m in items(&image["BlockDeviceMappings"]) {
                        let snapshot = m["Ebs"]["SnapshotId"]
                            .as_str()
                            .filter(|s| self.image_using(ctx, s).is_none())
                            .and_then(|s| self.get(ctx, "snapshot", s));
                        if let Some(r) = snapshot {
                            self.generic
                                .engine()
                                .delete(&ctx.sandbox, "snapshot", &r.id);
                        }
                    }
                }
                ok
            }
            "DescribeImageAttribute" => self.image_attribute(ctx, input)?,
            "ModifyImageAttribute" => {
                self.modify_image_attribute(ctx, input)?;
                ok
            }
            "EnableImageDeprecation" | "DisableImageDeprecation" => {
                let mut image = self.own(ctx, id)?;
                if op == "EnableImageDeprecation" {
                    let at = b["DeprecateAt"].as_str().unwrap_or_default();
                    if OffsetDateTime::parse(at, &Rfc3339).is_err() {
                        return Err(invalid("InvalidParameterValue", "Invalid DeprecateAt"));
                    }
                    image["DeprecationTime"] = json!(at);
                } else if let Some(o) = image.as_object_mut() {
                    o.remove("DeprecationTime");
                }
                self.put_image(ctx, &image)?;
                ok
            }
            _ => return Err(CloudError::not_implemented("ec2", op)),
        };
        Ok(self.render(ctx, "image", &out))
    }
}
