//! EBS volumes and their attachments, snapshots and key pairs.

use crate::{filters, invalid, matches, strings, Ec2};
use base64::{engine::general_purpose::STANDARD, Engine};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use ring::digest;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use time::format_description::well_known::Rfc3339;

const TYPES: [&str; 7] = ["gp2", "gp3", "io1", "io2", "st1", "sc1", "standard"];

/// The IOPS a volume of this type and size has when none is asked for.
fn default_iops(kind: &str, size: u64) -> Option<u64> {
    match kind {
        "gp3" => Some(3000),
        "gp2" => Some((size * 3).clamp(100, 16000)),
        _ => None,
    }
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}

fn truthy(v: &Value) -> bool {
    v.as_bool().unwrap_or(v == "true")
}

/// DER encoding of one value.
fn der(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let len = body.len();
    if len < 128 {
        out.push(len as u8);
    } else {
        let bytes: Vec<u8> = len
            .to_be_bytes()
            .into_iter()
            .skip_while(|&b| b == 0)
            .collect();
        out.push(0x80 | bytes.len() as u8);
        out.extend(bytes);
    }
    out.extend_from_slice(body);
    out
}

fn ssh_field(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let n = u32::from_be_bytes(b.get(..4)?.try_into().ok()?) as usize;
    let rest = &b[4..];
    Some((rest.get(..n)?, &rest[n..]))
}

fn colons(bytes: &[u8]) -> String {
    let pairs: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    pairs.join(":")
}

/// A new key pair: its public key line, and the private key with its PKCS#8 form.
#[allow(clippy::type_complexity)]
fn new_key_pair(b: &Value) -> Result<(String, Option<(String, Vec<u8>)>), CloudError> {
    if !matches!(b["KeyFormat"].as_str(), None | Some("pem")) {
        return Err(invalid(
            "InvalidParameterValue",
            "MCLE returns private keys in the pem format only",
        ));
    }
    let made = match b["KeyType"].as_str().unwrap_or("rsa") {
        "rsa" => mcle_identity::rsa_key_pair(),
        "ed25519" => mcle_identity::ed25519_key_pair(),
        other => {
            return Err(invalid(
                "InvalidParameterValue",
                &format!("Invalid value '{other}' for KeyType"),
            ))
        }
    };
    let made = made.ok_or_else(|| CloudError::internal("key generation failed"))?;
    Ok((made.public, Some((made.private, made.pkcs8))))
}

/// The type and fingerprint of an OpenSSH public key line. RSA keys are fingerprinted as the MD5 of
/// their DER form, ED25519 keys as the SHA-256 of their SSH form.
fn fingerprint(line: &str) -> Option<(&'static str, String)> {
    let mut words = line.split_whitespace();
    let kind = words.next()?;
    let blob = STANDARD.decode(words.next()?).ok()?;
    let (named, rest) = ssh_field(&blob)?;
    if named != kind.as_bytes() {
        return None;
    }
    match kind {
        "ssh-ed25519" => Some(("ed25519", STANDARD.encode(Sha256::digest(&blob)))),
        "ssh-rsa" => {
            let (e, rest) = ssh_field(rest)?;
            let (n, _) = ssh_field(rest)?;
            let key = der(0x30, &[der(0x02, n), der(0x02, e)].concat());
            // rsaEncryption with its NULL parameters.
            let algorithm = [
                0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05,
                0x00,
            ];
            let bits = der(0x03, &[&[0u8][..], &key].concat());
            let spki = der(0x30, &[&algorithm[..], &bits].concat());
            let hex = mcle_cloud_aws::md5::hex(&spki);
            let pairs: Vec<&str> = hex
                .as_bytes()
                .chunks(2)
                .filter_map(|c| std::str::from_utf8(c).ok())
                .collect();
            Some(("rsa", pairs.join(":")))
        }
        _ => None,
    }
}

/// One EBS volume an instance is launched with.
pub(crate) struct Device {
    pub name: String,
    pub delete_on_termination: bool,
    /// The volume record without what the instance decides.
    pub volume: Value,
}

fn device(name: &str, size: u64, kind: &str, delete: bool) -> Device {
    let mut volume = json!({
        "Size": size, "VolumeType": kind, "Encrypted": false, "MultiAttachEnabled": false,
        "Tags": [],
    });
    if let Some(iops) = default_iops(kind, size) {
        volume["Iops"] = json!(iops);
    }
    if kind == "gp3" {
        volume["Throughput"] = json!(125);
    }
    Device {
        name: name.to_string(),
        delete_on_termination: delete,
        volume,
    }
}

/// The mappings of the image, changed and extended by those of the request. A public image's
/// snapshots are not the caller's to copy, so only their size and type are taken.
fn with_image_mappings(image: Option<&Value>, b: &Value) -> Vec<Value> {
    let asked = b["BlockDeviceMapping"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let public = image.is_some_and(|i| i["Public"] == true);
    let mut out: Vec<Value> = image
        .and_then(|i| i["BlockDeviceMappings"].as_array())
        .cloned()
        .unwrap_or_default();
    for m in &mut out {
        if public {
            if let Some(ebs) = m["Ebs"].as_object_mut() {
                ebs.remove("SnapshotId");
            }
        }
    }
    for m in asked {
        match out.iter_mut().find(|o| o["DeviceName"] == m["DeviceName"]) {
            Some(o) if m.get("Ebs").is_some() => {
                if let (Some(into), Some(from)) = (o["Ebs"].as_object_mut(), m["Ebs"].as_object()) {
                    into.extend(from.clone());
                }
            }
            Some(o) => *o = m,
            None => out.push(m),
        }
    }
    out
}

impl Ec2 {
    /// The volumes `RunInstances` creates: the root volume and what `BlockDeviceMapping` adds or
    /// changes.
    pub(crate) fn block_devices(
        &self,
        ctx: &RequestContext,
        b: &Value,
        image: Option<&Value>,
    ) -> Result<Vec<Device>, CloudError> {
        let bad = |m: &str| invalid("InvalidBlockDeviceMapping", m);
        let root_device = image
            .and_then(|i| i["RootDeviceName"].as_str())
            .unwrap_or("/dev/xvda");
        let mut out = vec![device(root_device, 8, "gp3", true)];
        let asked = with_image_mappings(image, b);
        let mut seen = Vec::new();
        for m in &asked {
            let name = m["DeviceName"].as_str().unwrap_or_default();
            if name.is_empty() || seen.contains(&name) {
                return Err(bad("Invalid device name in the block device mapping"));
            }
            seen.push(name);
            if !m["VirtualName"].is_null() {
                return Err(bad("MCLE does not support instance store volumes"));
            }
            let root = name == root_device;
            if m.get("NoDevice").is_some_and(|v| !v.is_null()) {
                if root {
                    return Err(bad("The root device cannot be suppressed"));
                }
                continue;
            }
            let ebs = &m["Ebs"];
            let snapshot = match ebs["SnapshotId"].as_str() {
                Some(id) => Some(self.snapshot_of(ctx, id)?),
                None => None,
            };
            let from = snapshot.as_ref().and_then(|s| number(&s["VolumeSize"]));
            let size = number(&ebs["VolumeSize"])
                .or(from)
                .or(root.then_some(8))
                .ok_or_else(|| bad("A new volume needs VolumeSize or SnapshotId"))?;
            if size == 0 || size > 65536 || from.is_some_and(|s| size < s) {
                return Err(bad("Invalid volume size"));
            }
            let kind = ebs["VolumeType"].as_str().unwrap_or("gp2");
            let kind = if root && ebs["VolumeType"].is_null() {
                "gp3"
            } else {
                kind
            };
            if !TYPES.contains(&kind) {
                return Err(bad(&format!("Invalid volume type: {kind}")));
            }
            // Added volumes outlive the instance unless they say otherwise.
            let delete = match &ebs["DeleteOnTermination"] {
                Value::Null => root,
                v => truthy(v),
            };
            let mut d = device(name, size, kind, delete);
            if let Some(iops) = number(&ebs["Iops"]) {
                d.volume["Iops"] = json!(iops);
            }
            if let Some(t) = number(&ebs["Throughput"]) {
                d.volume["Throughput"] = json!(t);
            }
            if truthy(&ebs["Encrypted"]) {
                d.volume["Encrypted"] = json!(true);
            }
            if let Some(k) = ebs["KmsKeyId"].as_str() {
                d.volume["KmsKeyId"] = json!(k);
                d.volume["Encrypted"] = json!(true);
            }
            if let Some(s) = &snapshot {
                d.volume["SnapshotId"] = s["SnapshotId"].clone();
            }
            if root {
                out[0] = d;
            } else {
                out.push(d);
            }
        }
        let (encrypt, key) = self.ebs_default(ctx);
        if encrypt {
            for d in &mut out {
                d.volume["Encrypted"] = json!(true);
                if d.volume["KmsKeyId"].is_null() {
                    d.volume["KmsKeyId"] = json!(key);
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    pub(crate) fn volume(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        match op {
            "CreateVolume" => {
                let az = s("AvailabilityZone");
                if az.is_empty() {
                    return Err(invalid(
                        "MissingParameter",
                        "The request must contain the parameter availabilityZone",
                    ));
                }
                let kind = b["VolumeType"].as_str().unwrap_or("gp2").to_string();
                if !TYPES.contains(&kind.as_str()) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("Invalid volume type: {kind}"),
                    ));
                }
                let snapshot = match s("SnapshotId") {
                    id if id.is_empty() => None,
                    id => Some(self.snapshot_of(ctx, &id)?),
                };
                let of = |k: &str| snapshot.as_ref().map_or(Value::Null, |s| s[k].clone());
                let size = number(&b["Size"])
                    .or_else(|| number(&of("VolumeSize")))
                    .ok_or_else(|| {
                        invalid(
                            "MissingParameter",
                            "The request must contain the parameter size or snapshotId",
                        )
                    })?;
                if size == 0 || size > 65536 {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("Invalid volume size: {size}"),
                    ));
                }
                if number(&of("VolumeSize")).is_some_and(|s| size < s) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "The volume size is smaller than the snapshot",
                    ));
                }
                let id = self.id("vol");
                let mut v = json!({
                    "VolumeId": id, "Size": size, "VolumeType": kind, "State": "available",
                    "AvailabilityZone": az,
                    "Encrypted": truthy(&b["Encrypted"]) || truthy(&of("Encrypted")),
                    "MultiAttachEnabled": truthy(&b["MultiAttachEnabled"]),
                    "CreateTime": self.now(), "Tags": Self::tags_of(input), "Attachments": [],
                });
                if snapshot.is_some() {
                    v["SnapshotId"] = of("SnapshotId");
                }
                if let Some(iops) = number(&b["Iops"]).or_else(|| default_iops(&kind, size)) {
                    v["Iops"] = json!(iops);
                }
                if kind == "gp3" {
                    v["Throughput"] = json!(number(&b["Throughput"]).unwrap_or(125));
                }
                if let Some(k) = b["KmsKeyId"].as_str() {
                    v["KmsKeyId"] = json!(k);
                    v["Encrypted"] = json!(true);
                }
                let (encrypt, key) = self.ebs_default(ctx);
                if encrypt {
                    v["Encrypted"] = json!(true);
                    if v["KmsKeyId"].is_null() {
                        v["KmsKeyId"] = json!(key);
                    }
                }
                self.create(ctx, "volume", &id, v.clone())?;
                Ok(self.render(ctx, "volume", &v))
            }
            "DeleteVolume" => {
                let rec = self.need(ctx, "volume", &s("VolumeId"))?;
                if rec.body["State"] == "in-use" {
                    return Err(invalid(
                        "VolumeInUse",
                        &format!("Volume {} is currently attached", rec.name),
                    ));
                }
                self.generic
                    .engine()
                    .delete(&ctx.sandbox, "volume", &rec.id);
                Ok(self.render(ctx, "volume", &json!({"Return": true})))
            }
            "AttachVolume" => {
                let (vid, iid, device) = (s("VolumeId"), s("InstanceId"), s("Device"));
                let vol = self.need(ctx, "volume", &vid)?;
                let instance = self.need(ctx, "instance", &iid)?;
                if vol.body["State"] != "available" {
                    return Err(invalid(
                        "VolumeInUse",
                        &format!("{vid} is already attached to an instance"),
                    ));
                }
                if instance.body.pointer("/State/Name") == Some(&json!("terminated")) {
                    return Err(invalid(
                        "IncorrectState",
                        &format!("Instance '{iid}' is not in a valid state for this operation."),
                    ));
                }
                let zone = instance.body.pointer("/Placement/AvailabilityZone");
                if zone != Some(&vol.body["AvailabilityZone"]) {
                    return Err(invalid(
                        "InvalidVolume.ZoneMismatch",
                        &format!("The volume '{vid}' is not in the same availability zone as instance '{iid}'"),
                    ));
                }
                let mut mapped = instance.body["BlockDeviceMappings"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if device.is_empty() || mapped.iter().any(|m| m["DeviceName"] == device.as_str()) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("Invalid value '{device}' for unixDevice. Attachment point {device} is already in use"),
                    ));
                }
                let at = self.now();
                let attachment = json!({
                    "VolumeId": vid, "InstanceId": iid, "Device": device, "State": "attached",
                    "AttachTime": at, "DeleteOnTermination": false,
                });
                mapped.push(json!({"DeviceName": device, "Ebs": {"VolumeId": vid, "Status": "attached", "DeleteOnTermination": false, "AttachTime": at}}));
                let mut body = vol.body.clone();
                body["State"] = json!("in-use");
                body["Attachments"] = json!([attachment]);
                self.save(ctx, vol, body)?;
                let mut body = instance.body.clone();
                body["BlockDeviceMappings"] = Value::Array(mapped);
                self.save(ctx, instance, body)?;
                Ok(self.render(ctx, "volume", &attachment))
            }
            "DetachVolume" => {
                let vid = s("VolumeId");
                let vol = self.need(ctx, "volume", &vid)?;
                let mut attachment = vol.body["Attachments"][0].clone();
                let asked = |k: &str, have: &Value| b[k].as_str().is_none_or(|w| have[k] == w);
                if attachment.is_null()
                    || !asked("InstanceId", &attachment)
                    || !asked("Device", &attachment)
                {
                    return Err(invalid(
                        "IncorrectState",
                        &format!("Volume '{vid}' is not attached as asked"),
                    ));
                }
                let iid = attachment["InstanceId"].as_str().unwrap_or_default();
                let instance = self.get(ctx, "instance", iid);
                if let Some(instance) = instance {
                    if instance.body["RootDeviceName"] == attachment["Device"] {
                        return Err(invalid(
                            "OperationNotPermitted",
                            &format!("Unable to detach root volume '{vid}' from instance '{iid}'"),
                        ));
                    }
                    let mut body = instance.body.clone();
                    if let Some(m) = body["BlockDeviceMappings"].as_array_mut() {
                        m.retain(|m| m["Ebs"]["VolumeId"] != vid.as_str());
                    }
                    self.save(ctx, instance, body)?;
                }
                let mut body = vol.body.clone();
                body["State"] = json!("available");
                body["Attachments"] = json!([]);
                self.save(ctx, vol, body)?;
                attachment["State"] = json!("detaching");
                Ok(self.render(ctx, "volume", &attachment))
            }
            "ModifyVolume" => {
                let vol = self.need(ctx, "volume", &s("VolumeId"))?;
                let old = vol.body.clone();
                let old_size = number(&old["Size"]).unwrap_or(0);
                let size = number(&b["Size"]).unwrap_or(old_size);
                if size < old_size {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("New size cannot be smaller than existing size of {old_size}GiB"),
                    ));
                }
                let kind = b["VolumeType"]
                    .as_str()
                    .map_or_else(|| old["VolumeType"].clone(), |k| json!(k));
                let kind_name = kind.as_str().unwrap_or_default().to_string();
                if !TYPES.contains(&kind_name.as_str()) {
                    return Err(invalid(
                        "InvalidParameterValue",
                        &format!("Invalid volume type: {kind_name}"),
                    ));
                }
                let changed_type = old["VolumeType"] != kind;
                let mut body = old.clone();
                body["Size"] = json!(size);
                body["VolumeType"] = kind.clone();
                let iops = number(&b["Iops"])
                    .or_else(|| {
                        (changed_type || kind_name == "gp2")
                            .then(|| default_iops(&kind_name, size))
                            .flatten()
                    })
                    .or_else(|| number(&old["Iops"]));
                let throughput = (kind_name == "gp3").then(|| {
                    number(&b["Throughput"])
                        .or_else(|| number(&old["Throughput"]))
                        .unwrap_or(125)
                });
                if let Some(o) = body.as_object_mut() {
                    o.remove("Iops");
                    o.remove("Throughput");
                }
                if let Some(v) = iops {
                    body["Iops"] = json!(v);
                }
                if let Some(v) = throughput {
                    body["Throughput"] = json!(v);
                }
                let now = self.now();
                let mut change = json!({
                    "VolumeId": vol.name, "ModificationState": "completed", "Progress": 100,
                    "StartTime": now, "EndTime": now,
                });
                for k in ["Size", "VolumeType", "Iops", "Throughput"] {
                    change[format!("Original{k}")] = old[k].clone();
                    change[format!("Target{k}")] = body[k].clone();
                }
                if let Some(o) = change.as_object_mut() {
                    o.retain(|_, v| !v.is_null());
                }
                body["_modification"] = change.clone();
                self.save(ctx, vol, body)?;
                Ok(self.render(ctx, "volume", &json!({ "VolumeModification": change })))
            }
            "DescribeVolumesModifications" => {
                let ids = strings(b.get("VolumeId"));
                let parent = Self::parent(ctx).1;
                let mut recs = self.generic.engine().list(&ctx.sandbox, "volume", &parent);
                if !ids.is_empty() {
                    recs.retain(|r| ids.contains(&r.name));
                }
                let f = filters(input);
                let changes: Vec<Value> = recs
                    .iter()
                    .filter_map(|r| r.body.get("_modification"))
                    .filter(|m| matches(m, &f))
                    .cloned()
                    .collect();
                if !ids.is_empty() && changes.is_empty() {
                    return Err(invalid(
                        "InvalidVolumeModification.NotFound",
                        "No volume modification was found",
                    ));
                }
                Ok(self.render(ctx, "volume", &json!({ "VolumesModifications": changes })))
            }
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }

    fn snapshot_of(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.get(ctx, "snapshot", id)
            .map(|r| r.body)
            .ok_or_else(|| {
                invalid(
                    "InvalidSnapshot.NotFound",
                    &format!("The snapshot '{id}' does not exist."),
                )
            })
    }

    /// Snapshots are records of a volume; they hold no data.
    pub(crate) fn snapshot(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let s = |k: &str| b[k].as_str().unwrap_or_default().to_string();
        let (account, parent) = Self::parent(ctx);
        match op {
            "CreateSnapshot" => {
                let volume = self.need(ctx, "volume", &s("VolumeId"))?.body;
                let id = self.id("snap");
                let mut v = json!({
                    "SnapshotId": id, "VolumeId": volume["VolumeId"], "VolumeSize": volume["Size"],
                    "State": "completed", "Progress": "100%", "StartTime": self.now(),
                    "OwnerId": account, "Description": s("Description"),
                    "Encrypted": volume["Encrypted"], "StorageTier": "standard",
                    "Tags": Self::tags_of(input),
                });
                if let Some(k) = volume.get("KmsKeyId") {
                    v["KmsKeyId"] = k.clone();
                }
                self.create(ctx, "snapshot", &id, v.clone())?;
                Ok(self.render(ctx, "snapshot", &v))
            }
            "DeleteSnapshot" => {
                let id = s("SnapshotId");
                self.snapshot_of(ctx, &id)?;
                if let Some(image) = self.image_using(ctx, &id) {
                    return Err(invalid(
                        "InvalidSnapshot.InUse",
                        &format!("The snapshot {id} is currently in use by {image}"),
                    ));
                }
                if let Some(r) = self.get(ctx, "snapshot", &id) {
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, "snapshot", &r.id);
                }
                Ok(self.render(ctx, "snapshot", &json!({"Return": true})))
            }
            "DescribeSnapshots" => {
                if !strings(b.get("RestorableBy")).is_empty() {
                    return Err(invalid(
                        "InvalidParameterValue",
                        "MCLE does not support RestorableByUserIds",
                    ));
                }
                let ids = strings(b.get("SnapshotId"));
                for id in &ids {
                    self.snapshot_of(ctx, id)?;
                }
                let owners = strings(b.get("Owner"));
                let f = filters(input);
                let mut found: Vec<Value> = self
                    .generic
                    .engine()
                    .list(&ctx.sandbox, "snapshot", &parent)
                    .into_iter()
                    .filter(|r| ids.is_empty() || ids.contains(&r.name))
                    .map(|r| crate::common::shown(r.body))
                    .filter(|_| {
                        owners.is_empty() || owners.iter().any(|o| o == "self" || o == &account)
                    })
                    .filter(|v| matches(v, &f))
                    .collect();
                found.sort_by_key(|v| v["SnapshotId"].as_str().map(str::to_string));
                Ok(self.render(ctx, "snapshot", &json!({ "Snapshots": found })))
            }
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }

    pub(crate) fn key_pair(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let (_, parent) = Self::parent(ctx);
        let mut keys = self
            .generic
            .engine()
            .list(&ctx.sandbox, "key_pair", &parent);
        keys.sort_by_key(|r| r.body["KeyName"].as_str().map(str::to_string));
        match op {
            "ImportKeyPair" | "CreateKeyPair" => {
                let name = b["KeyName"].as_str().unwrap_or_default();
                if name.is_empty() || name.len() > 255 {
                    return Err(invalid("InvalidParameterValue", "Invalid key name"));
                }
                if keys.iter().any(|k| k.body["KeyName"] == name) {
                    return Err(invalid(
                        "InvalidKeyPair.Duplicate",
                        &format!("The keypair '{name}' already exists."),
                    ));
                }
                let (public, material) = if op == "CreateKeyPair" {
                    new_key_pair(b)?
                } else {
                    let sent = b["PublicKeyMaterial"].as_str().unwrap_or_default();
                    let text = STANDARD
                        .decode(sent)
                        .ok()
                        .and_then(|v| String::from_utf8(v).ok())
                        .unwrap_or_default();
                    (text, None)
                };
                let (kind, mut print) = fingerprint(&public).ok_or_else(|| {
                    invalid(
                        "InvalidKey.Format",
                        "Key is not in valid OpenSSH public key format",
                    )
                })?;
                // An RSA key EC2 made is fingerprinted by its private half.
                if let Some(pkcs8) = material.as_ref().map(|m| &m.1).filter(|d| !d.is_empty()) {
                    let digest = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, pkcs8);
                    print = colons(digest.as_ref());
                }
                let id = self.id("key");
                let record = json!({
                    "KeyPairId": id, "KeyName": name, "KeyFingerprint": print, "KeyType": kind,
                    "PublicKey": public.trim(), "CreateTime": self.now(), "Tags": Self::tags_of(input),
                });
                self.create(ctx, "key_pair", &id, record.clone())?;
                let mut out = json!({"KeyPairId": id, "KeyName": name, "KeyFingerprint": print, "Tags": record["Tags"]});
                // The private key is returned here and not kept.
                if let Some((private, _)) = material {
                    out["KeyMaterial"] = json!(private);
                }
                Ok(self.render(ctx, "key_pair", &out))
            }
            "DescribeKeyPairs" => {
                for (input_key, field) in [("KeyName", "KeyName"), ("KeyPairId", "KeyPairId")] {
                    let wanted = strings(b.get(input_key));
                    if wanted.is_empty() {
                        continue;
                    }
                    if let Some(missing) = wanted
                        .iter()
                        .find(|w| !keys.iter().any(|k| k.body[field] == w.as_str()))
                    {
                        return Err(invalid(
                            "InvalidKeyPair.NotFound",
                            &format!("The key pair '{missing}' does not exist"),
                        ));
                    }
                    keys.retain(|k| wanted.iter().any(|w| k.body[field] == w.as_str()));
                }
                let mut f = filters(input);
                for (name, _) in &mut f {
                    if name == "fingerprint" {
                        *name = "key-fingerprint".into();
                    }
                }
                keys.retain(|k| matches(&k.body, &f));
                let with_key = truthy(&b["IncludePublicKey"]);
                let shown: Vec<Value> = keys
                    .into_iter()
                    .map(|k| {
                        let mut v = k.body;
                        if let Some(o) = v.as_object_mut() {
                            if !with_key {
                                o.remove("PublicKey");
                            }
                        }
                        v
                    })
                    .collect();
                Ok(self.render(ctx, "key_pair", &json!({ "KeyPairs": shown })))
            }
            "DeleteKeyPair" => {
                // Deleting a key pair that is not there succeeds.
                let found = keys.iter().find(|k| {
                    b["KeyName"]
                        .as_str()
                        .is_some_and(|n| k.body["KeyName"] == n)
                        || b["KeyPairId"].as_str().is_some_and(|i| k.name == i)
                });
                let mut out = json!({"Return": true});
                if let Some(k) = found {
                    self.generic
                        .engine()
                        .delete(&ctx.sandbox, "key_pair", &k.id);
                    out["KeyPairId"] = json!(k.name);
                }
                Ok(self.render(ctx, "key_pair", &out))
            }
            _ => Err(CloudError::not_implemented("ec2", op)),
        }
    }
}
