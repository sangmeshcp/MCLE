//! EBS volumes and their attachments, and imported key pairs.

use crate::{filters, invalid, matches, strings, Ec2};
use base64::{engine::general_purpose::STANDARD, Engine};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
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

impl Ec2 {
    fn now(&self) -> String {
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
                let snapshot = s("SnapshotId");
                if !snapshot.is_empty() {
                    return Err(invalid(
                        "InvalidSnapshot.NotFound",
                        &format!("The snapshot '{snapshot}' does not exist."),
                    ));
                }
                let size = number(&b["Size"]).ok_or_else(|| {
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
                let id = self.id("vol");
                let mut v = json!({
                    "VolumeId": id, "Size": size, "VolumeType": kind, "State": "available",
                    "AvailabilityZone": az, "Encrypted": truthy(&b["Encrypted"]),
                    "MultiAttachEnabled": truthy(&b["MultiAttachEnabled"]),
                    "CreateTime": self.now(), "Tags": Self::tags_of(input), "Attachments": [],
                });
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
            "ImportKeyPair" => {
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
                let material = b["PublicKeyMaterial"].as_str().unwrap_or_default();
                let text = STANDARD
                    .decode(material)
                    .ok()
                    .and_then(|v| String::from_utf8(v).ok())
                    .unwrap_or_default();
                let (kind, print) = fingerprint(&text).ok_or_else(|| {
                    invalid(
                        "InvalidKey.Format",
                        "Key is not in valid OpenSSH public key format",
                    )
                })?;
                let id = self.id("key");
                let record = json!({
                    "KeyPairId": id, "KeyName": name, "KeyFingerprint": print, "KeyType": kind,
                    "PublicKey": text.trim(), "CreateTime": self.now(), "Tags": Self::tags_of(input),
                });
                self.create(ctx, "key_pair", &id, record.clone())?;
                let out = json!({"KeyPairId": id, "KeyName": name, "KeyFingerprint": print, "Tags": record["Tags"]});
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
