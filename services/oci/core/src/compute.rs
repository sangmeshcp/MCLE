//! Compute and block storage: instances with their VNICs, private IPs and boot volumes, block
//! volumes and their attachments, and the platform images and shapes instances launch from.

use crate::{
    Core, BACKUP_ASSIGNMENT, BOOT_VOLUME, BOOT_VOLUME_ATTACHMENT, BOOT_VOLUME_BACKUP, IMAGE,
    INSTANCE, KINDS, PRIVATE_IP, SUBNET, VNIC, VNIC_ATTACHMENT, VOLUME, VOLUME_ATTACHMENT,
    VOLUME_BACKUP,
};
use mcle_cloud_oci::ocid::{self, invalid, one, Kind, Ocids};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

/// (display name, operating system, version) of the platform images every region offers.
const IMAGES: [(&str, &str, &str); 4] = [
    ("Oracle-Linux-8.10-2026.10.31-0", "Oracle Linux", "8"),
    ("Oracle-Linux-9.6-2026.10.31-0", "Oracle Linux", "9"),
    (
        "Canonical-Ubuntu-22.04-2026.10.31-0",
        "Canonical Ubuntu",
        "22.04",
    ),
    (
        "Canonical-Ubuntu-24.04-2026.10.31-0",
        "Canonical Ubuntu",
        "24.04",
    ),
];

/// (shape, OCPUs, memory in GB, flexible).
const SHAPES: [(&str, f64, f64, bool); 8] = [
    ("VM.Standard.E3.Flex", 1.0, 16.0, true),
    ("VM.Standard.E4.Flex", 1.0, 16.0, true),
    ("VM.Standard.E5.Flex", 1.0, 12.0, true),
    ("VM.Standard.A1.Flex", 1.0, 6.0, true),
    ("VM.Standard3.Flex", 1.0, 16.0, true),
    ("VM.Standard2.1", 1.0, 15.0, false),
    ("VM.Standard2.2", 2.0, 30.0, false),
    ("VM.Standard.E2.1.Micro", 1.0, 1.0, false),
];

/// Operations named after an action rather than the standard verb.
const ALIASES: [(&str, &str); 6] = [
    ("LaunchInstance", "CreateInstance"),
    ("TerminateInstance", "DeleteInstance"),
    ("AttachVnic", "CreateVnicAttachment"),
    ("DetachVnic", "DeleteVnicAttachment"),
    ("AttachVolume", "CreateVolumeAttachment"),
    ("DetachVolume", "DeleteVolumeAttachment"),
];

fn images(region: &str) -> Vec<Value> {
    IMAGES
        .iter()
        .enumerate()
        .map(|(i, (name, os, ver))| {
            json!({
                "id": format!("ocid1.image.oc1.{region}.{}{i}", "i".repeat(59)),
                "compartmentId": Value::Null,
                "displayName": name,
                "operatingSystem": os,
                "operatingSystemVersion": ver,
                "lifecycleState": "AVAILABLE",
                "launchMode": "NATIVE",
                "createImageAllowed": true,
                "sizeInMBs": 47694,
                "billableSizeInGBs": 3,
                "listingType": "NONE",
                "baseImageId": Value::Null,
                "timeCreated": "2026-10-31T00:00:00.000Z",
                "agentFeatures": {"isMonitoringSupported": true, "isManagementSupported": true},
                "launchOptions": launch_options(),
                "freeformTags": {},
                "definedTags": {},
            })
        })
        .collect()
}

/// The Oracle-defined backup policies.
fn backup_policies(region: &str) -> Vec<Value> {
    [("gold", "ONE_DAY"), ("silver", "ONE_WEEK"), ("bronze", "ONE_MONTH")]
        .iter()
        .map(|(name, period)| {
            json!({
                "id": format!("ocid1.volumebackuppolicy.oc1.{region}.{name}"),
                "displayName": name,
                "compartmentId": Value::Null,
                "destinationRegion": Value::Null,
                "schedules": [{"backupType": "INCREMENTAL", "period": period, "retentionSeconds": 2_592_000, "timeZone": "UTC", "hourOfDay": 0, "offsetType": "STRUCTURED"}],
                "timeCreated": "2026-01-01T00:00:00.000Z",
                "freeformTags": {},
                "definedTags": {},
            })
        })
        .collect()
}

fn shapes() -> Vec<Value> {
    SHAPES
        .iter()
        .map(|(shape, ocpus, mem, flex)| {
            let mut v = json!({
                "shape": shape,
                "ocpus": ocpus,
                "memoryInGBs": mem,
                "isFlexible": flex,
                "processorDescription": "2.55 GHz AMD EPYC",
                "networkingBandwidthInGbps": 1.0,
                "maxVnicAttachments": 2,
                "gpus": 0,
                "localDisks": 0,
                "billingType": "PAID",
            });
            if *flex {
                v["ocpuOptions"] = json!({"min": 1.0, "max": 64.0});
                v["memoryOptions"] = json!({"minInGBs": 1.0, "maxInGBs": 1024.0, "defaultPerOcpuInGBs": mem, "minPerOcpuInGBs": 1.0, "maxPerOcpuInGBs": 64.0});
            }
            v
        })
        .collect()
}

fn launch_options() -> Value {
    json!({
        "bootVolumeType": "PARAVIRTUALIZED",
        "firmware": "UEFI_64",
        "networkType": "PARAVIRTUALIZED",
        "remoteDataVolumeType": "PARAVIRTUALIZED",
        "isPvEncryptionInTransitEnabled": false,
        "isConsistentVolumeNamingEnabled": true,
    })
}

/// Whether IPv4 CIDR `outer` covers `inner`.
pub(crate) fn contains(outer: &str, inner: &str) -> bool {
    let parse = |c: &str| {
        let (ip, bits) = c.split_once('/')?;
        let ip = ip.parse::<std::net::Ipv4Addr>().ok()?;
        Some((
            u32::from(ip),
            bits.parse::<u32>().ok().filter(|b| *b <= 32)?,
        ))
    };
    let (Some((a, n)), Some((b, m))) = (parse(outer), parse(inner)) else {
        return false;
    };
    m >= n && (n == 0 || a >> (32 - n) == b >> (32 - n))
}

/// The `n`th address of an IPv4 CIDR.
pub(crate) fn nth_ip(cidr: &str, n: u32) -> String {
    let base = cidr.split('/').next().unwrap_or_default();
    let ip = base
        .split('.')
        .filter_map(|o| o.parse::<u32>().ok())
        .fold(0u32, |a, o| (a << 8) | o)
        .wrapping_add(n);
    format!(
        "{}.{}.{}.{}",
        ip >> 24,
        (ip >> 16) & 255,
        (ip >> 8) & 255,
        ip & 255
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

impl Core {
    /// A platform image or one made in this sandbox.
    pub(crate) fn image(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        images(&Ocids::region(ctx))
            .into_iter()
            .find(|i| i["id"] == id)
            .map_or_else(|| self.require(ctx, IMAGE, id), Ok)
    }

    fn shape(&self, name: &str, config: &Value) -> Result<Value, CloudError> {
        let (_, ocpus, mem, flex) = SHAPES
            .iter()
            .find(|s| s.0 == name)
            .ok_or_else(|| invalid(format!("Shape {name} is not valid")))?;
        let ocpus = if *flex {
            config["ocpus"].as_f64().unwrap_or(*ocpus)
        } else {
            *ocpus
        };
        let mem = if *flex {
            config["memoryInGBs"].as_f64().unwrap_or(mem * ocpus)
        } else {
            *mem
        };
        Ok(json!({
            "ocpus": ocpus,
            "memoryInGBs": mem,
            "vcpus": (ocpus * 2.0) as i64,
            "baselineOcpuUtilization": config["baselineOcpuUtilization"].as_str().unwrap_or("BASELINE_1_1"),
            "processorDescription": "2.55 GHz AMD EPYC",
            "networkingBandwidthInGbps": 1.0,
            "maxVnicAttachments": 2,
            "gpus": 0,
            "localDisks": 0,
        }))
    }

    /// A VNIC in `subnet` with its private IP, attached to `instance`.
    fn create_vnic(
        &self,
        ctx: &RequestContext,
        instance: &Value,
        details: &Value,
        primary: bool,
        attach: &Value,
    ) -> Result<Value, CloudError> {
        let subnet_id = str_of(details, "subnetId");
        let subnet = self.require(ctx, SUBNET, subnet_id)?;
        let taken = self
            .ocids
            .all(ctx, &KINDS[PRIVATE_IP], None)
            .iter()
            .filter(|p| p["subnetId"] == subnet_id)
            .count() as u32;
        let ip = details["privateIp"].as_str().map_or_else(
            || nth_ip(str_of(&subnet, "cidrBlock"), 2 + taken),
            str::to_string,
        );
        let public = details["assignPublicIp"]
            .as_bool()
            .unwrap_or(subnet["prohibitPublicIpOnVnic"] != true);
        if public && subnet["prohibitPublicIpOnVnic"] == true {
            return Err(invalid("The subnet prohibits public IPs on VNICs"));
        }
        let mac = self.ocids.new_ocid(ctx, "m");
        let mac = format!(
            "02:00:17:{}:{}:{}",
            &mac[mac.len() - 6..mac.len() - 4],
            &mac[mac.len() - 4..mac.len() - 2],
            &mac[mac.len() - 2..]
        )
        .to_ascii_uppercase();
        let hostname = details["hostnameLabel"].clone();
        let mut vnic = obj(json!({
            "availabilityDomain": instance["availabilityDomain"],
            "compartmentId": instance["compartmentId"],
            "displayName": details["displayName"].as_str().unwrap_or(str_of(instance, "displayName")),
            "hostnameLabel": hostname,
            "isPrimary": primary,
            "macAddress": mac,
            "privateIp": ip,
            "publicIp": if public { json!(nth_ip("129.80.0.0/16", 10 + taken)) } else { Value::Null },
            "subnetId": subnet_id,
            "nsgIds": details["nsgIds"].as_array().cloned().unwrap_or_default(),
            "skipSourceDestCheck": details["skipSourceDestCheck"].as_bool().unwrap_or(false),
            "ipv6Addresses": [],
            "vlanId": Value::Null,
            "freeformTags": details["freeformTags"].clone(),
            "definedTags": details["definedTags"].clone(),
        }));
        for k in ["freeformTags", "definedTags"] {
            if vnic[k].is_null() {
                vnic.remove(k);
            }
        }
        let vnic = self.ocids.create(ctx, &KINDS[VNIC], vnic)?;
        self.ocids.create(
            ctx,
            &KINDS[PRIVATE_IP],
            obj(json!({
                "availabilityDomain": instance["availabilityDomain"],
                "compartmentId": instance["compartmentId"],
                "displayName": vnic["displayName"],
                "hostnameLabel": hostname,
                "ipAddress": ip,
                "isPrimary": true,
                "subnetId": subnet_id,
                "vnicId": vnic["id"],
                "vlanId": Value::Null,
            })),
        )?;
        self.ocids.create(
            ctx,
            &KINDS[VNIC_ATTACHMENT],
            obj(json!({
                "availabilityDomain": instance["availabilityDomain"],
                "compartmentId": instance["compartmentId"],
                "displayName": attach["displayName"],
                "instanceId": instance["id"],
                "nicIndex": attach["nicIndex"].as_i64().unwrap_or(0),
                "subnetId": subnet_id,
                "vnicId": vnic["id"],
                "vlanTag": 0,
                "vlanId": Value::Null,
            })),
        )
    }

    fn remove_vnic(&self, ctx: &RequestContext, att: &Value) -> Result<(), CloudError> {
        let vnic = str_of(att, "vnicId");
        for p in self.ocids.all(ctx, &KINDS[PRIVATE_IP], None) {
            if p["vnicId"] == vnic {
                self.ocids
                    .delete(ctx, &KINDS[PRIVATE_IP], str_of(&p, "id"))?;
            }
        }
        let _ = self.ocids.delete(ctx, &KINDS[VNIC], vnic);
        self.ocids
            .delete(ctx, &KINDS[VNIC_ATTACHMENT], str_of(att, "id"))?;
        Ok(())
    }

    pub(crate) fn launch(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let region = Ocids::region(ctx);
        let mut b = obj(input.body.clone());
        let vnic = b.remove("createVnicDetails").unwrap_or_else(
            || json!({"subnetId": b.get("subnetId").cloned().unwrap_or(Value::Null)}),
        );
        b.remove("subnetId");
        let source = b
            .get("sourceDetails")
            .cloned()
            .unwrap_or_else(|| json!({"sourceType": "image", "imageId": b.get("imageId").cloned().unwrap_or(Value::Null)}));
        let image_id = source["imageId"].as_str().unwrap_or_default().to_string();
        if source["sourceType"] == "image" {
            self.image(ctx, &image_id)?;
        }
        self.require(ctx, SUBNET, str_of(&vnic, "subnetId"))?;
        let shape = b
            .get("shape")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let config = self.shape(&shape, b.get("shapeConfig").unwrap_or(&Value::Null))?;
        let boot_size = source["bootVolumeSizeInGBs"]
            .as_i64()
            .or_else(|| {
                source["bootVolumeSizeInGBs"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
            })
            .unwrap_or(47);
        let mut src = obj(source.clone());
        src.insert("bootVolumeSizeInGBs".into(), json!(boot_size));
        if src.get("bootVolumeVpusPerGB").is_none_or(Value::is_null) {
            src.insert("bootVolumeVpusPerGB".into(), json!(10));
        }
        b.insert("sourceDetails".into(), Value::Object(src));
        b.insert("shapeConfig".into(), config);
        b.insert("imageId".into(), json!(image_id));
        b.insert("region".into(), json!(region));
        let defaults = json!({
            "faultDomain": "FAULT-DOMAIN-1",
            "launchMode": "PARAVIRTUALIZED",
            "metadata": {},
            "extendedMetadata": {},
            "launchOptions": launch_options(),
            "agentConfig": {"isMonitoringDisabled": false, "isManagementDisabled": false, "areAllPluginsDisabled": false, "pluginsConfig": []},
            "availabilityConfig": {"recoveryAction": "RESTORE_INSTANCE", "isLiveMigrationPreferred": false},
            "instanceOptions": {"areLegacyImdsEndpointsDisabled": false},
            "platformConfig": Value::Null,
            "capacityReservationId": Value::Null,
            "dedicatedVmHostId": Value::Null,
            "isCrossNumaNode": false,
            "securityAttributes": {},
            "systemTags": {},
        });
        for (k, v) in obj(defaults) {
            if b.get(&k).is_none_or(Value::is_null) {
                b.insert(k, v);
            }
        }
        if b.get("displayName").is_none_or(Value::is_null) {
            b.insert(
                "displayName".into(),
                json!(format!(
                    "instance{}",
                    self.ocids.now().replace([':', '-', '.'], "")
                )),
            );
        }
        let instance = self.ocids.create(ctx, &KINDS[INSTANCE], b)?;
        self.create_vnic(
            ctx,
            &instance,
            &vnic,
            true,
            &json!({"displayName": vnic["displayName"]}),
        )?;
        let boot = self.ocids.create(
            ctx,
            &KINDS[BOOT_VOLUME],
            obj(json!({
                "availabilityDomain": instance["availabilityDomain"],
                "compartmentId": instance["compartmentId"],
                "displayName": format!("{} (Boot Volume)", str_of(&instance, "displayName")),
                "imageId": image_id,
                "sizeInGBs": boot_size,
                "sizeInMBs": boot_size * 1024,
                "vpusPerGB": instance["sourceDetails"]["bootVolumeVpusPerGB"],
                "isHydrated": true,
                "isAutoTuneEnabled": false,
                "autotunePolicies": [],
                "bootVolumeReplicas": [],
                "kmsKeyId": instance["sourceDetails"]["kmsKeyId"],
                "volumeGroupId": Value::Null,
                "systemTags": {},
            })),
        )?;
        self.ocids.create(
            ctx,
            &KINDS[BOOT_VOLUME_ATTACHMENT],
            obj(json!({
                "availabilityDomain": instance["availabilityDomain"],
                "compartmentId": instance["compartmentId"],
                "bootVolumeId": boot["id"],
                "instanceId": instance["id"],
                "displayName": "Remote boot attachment",
                "isPvEncryptionInTransitEnabled": false,
                "encryptionInTransitType": "NONE",
            })),
        )?;
        Ok(one(instance))
    }

    pub(crate) fn terminate(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("instanceId").unwrap_or_default();
        self.require(ctx, INSTANCE, id)?;
        let preserve = input.query("preserveBootVolume") == Some("true");
        for att in self.ocids.all(ctx, &KINDS[VNIC_ATTACHMENT], None) {
            if att["instanceId"] == id {
                self.remove_vnic(ctx, &att)?;
            }
        }
        for att in self.ocids.all(ctx, &KINDS[VOLUME_ATTACHMENT], None) {
            if att["instanceId"] == id {
                self.ocids
                    .delete(ctx, &KINDS[VOLUME_ATTACHMENT], str_of(&att, "id"))?;
            }
        }
        for att in self.ocids.all(ctx, &KINDS[BOOT_VOLUME_ATTACHMENT], None) {
            if att["instanceId"] == id {
                self.ocids
                    .delete(ctx, &KINDS[BOOT_VOLUME_ATTACHMENT], str_of(&att, "id"))?;
                if !preserve {
                    let _ =
                        self.ocids
                            .delete(ctx, &KINDS[BOOT_VOLUME], str_of(&att, "bootVolumeId"));
                }
            }
        }
        self.ocids.delete(ctx, &KINDS[INSTANCE], id)?;
        Ok(OpOutput::empty(204))
    }

    fn attach_volume(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let instance = self.require(ctx, INSTANCE, str_of(b, "instanceId"))?;
        let volume = self.require(ctx, VOLUME, str_of(b, "volumeId"))?;
        let shareable = b["isShareable"] == true;
        let existing: Vec<Value> = self
            .ocids
            .all(ctx, &KINDS[VOLUME_ATTACHMENT], None)
            .into_iter()
            .filter(|a| a["volumeId"] == volume["id"])
            .collect();
        if existing.iter().any(|a| a["instanceId"] == instance["id"])
            || (!shareable && !existing.is_empty())
        {
            return Err(ocid::conflict(format!(
                "The volume {} is already attached.",
                str_of(&volume, "id")
            )));
        }
        let kind = b["type"].as_str().unwrap_or("paravirtualized");
        let mut a = obj(json!({
            "attachmentType": kind,
            "availabilityDomain": instance["availabilityDomain"],
            "compartmentId": instance["compartmentId"],
            "instanceId": instance["id"],
            "volumeId": volume["id"],
            "displayName": b["displayName"].as_str().unwrap_or("volumeattachment"),
            "device": b["device"],
            "isReadOnly": b["isReadOnly"].as_bool().unwrap_or(false),
            "isShareable": shareable,
            "isPvEncryptionInTransitEnabled": b["isPvEncryptionInTransitEnabled"].as_bool().unwrap_or(false),
            "isMultipath": false,
            "isVolumeCreatedDuringLaunch": false,
            "encryptionInTransitType": "NONE",
        }));
        if kind == "iscsi" {
            let n = existing.len() as u32 + 2;
            a.insert("ipv4".into(), json!(nth_ip("169.254.2.0/24", n)));
            a.insert(
                "iqn".into(),
                json!(format!(
                    "iqn.2015-12.com.oracleiaas:{}",
                    self.ocids
                        .new_ocid(ctx, "x")
                        .rsplit('.')
                        .next()
                        .unwrap_or_default()
                )),
            );
            a.insert("port".into(), json!(3260));
            a.insert("iscsiLoginState".into(), json!("UNKNOWN"));
            a.insert("isAgentAutoIscsiLoginEnabled".into(), json!(false));
            if b["useChap"] == true {
                a.insert("chapUsername".into(), json!(str_of(&instance, "id")));
                a.insert("chapSecret".into(), json!("mcle-chap-secret"));
            }
        }
        if b["useChap"] == true {
            a.insert("useChap".into(), json!(true));
        }
        self.ocids
            .create(ctx, &KINDS[VOLUME_ATTACHMENT], a)
            .map(one)
    }

    fn back_up(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        source: usize,
        field: &str,
        backup: usize,
    ) -> Result<OpOutput, CloudError> {
        let mut b = obj(input.body.clone());
        let id = str_of(&input.body, field).to_string();
        let volume = self.require(ctx, source, &id)?;
        let size = volume["sizeInGBs"].as_i64().unwrap_or(50);
        let ty = match str_of(&input.body, "type") {
            "" => "INCREMENTAL",
            t @ ("FULL" | "INCREMENTAL") => t,
            t => return Err(invalid(format!("Unknown backup type {t}"))),
        }
        .to_string();
        let now = self.ocids.now();
        for (k, v) in [
            ("type", json!(ty)),
            ("sourceType", json!("MANUAL")),
            ("sizeInGBs", json!(size)),
            ("sizeInMBs", json!(size * 1024)),
            ("uniqueSizeInGBs", json!(size)),
            ("uniqueSizeInMbs", json!(size * 1024)),
            ("timeRequestReceived", json!(now)),
            ("expirationTime", Value::Null),
        ] {
            b.insert(k.into(), v);
        }
        if b.get("compartmentId").is_none_or(Value::is_null) {
            b.insert("compartmentId".into(), volume["compartmentId"].clone());
        }
        if b.get("displayName").is_none_or(Value::is_null) {
            let name = volume["displayName"].as_str().unwrap_or("volume");
            b.insert("displayName".into(), json!(format!("{name} backup")));
        }
        self.ocids.create(ctx, &KINDS[backup], b).map(one)
    }

    /// Fills a new volume from the backup or volume its `sourceDetails` names.
    fn restore(
        &self,
        ctx: &RequestContext,
        body: &mut Map<String, Value>,
    ) -> Result<(), CloudError> {
        let Some(source) = body.get("sourceDetails").filter(|s| !s.is_null()) else {
            return Ok(());
        };
        let kind = match source["type"].as_str() {
            Some("volumeBackup") => VOLUME_BACKUP,
            Some("volume") => VOLUME,
            _ => {
                return Err(invalid(
                    "MCLE creates volumes from a volume or a volume backup only",
                ))
            }
        };
        let from = self.require(ctx, kind, source["id"].as_str().unwrap_or_default())?;
        let least = from["sizeInGBs"].as_i64().unwrap_or(50);
        let wanted = body.get("sizeInGBs").and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        });
        if wanted.is_some_and(|w| w < least) {
            return Err(invalid(format!("sizeInGBs must be at least {least}")));
        }
        body.entry("sizeInGBs").or_insert(json!(least));
        Ok(())
    }

    fn fill_volume(&self, body: &mut Map<String, Value>) {
        let size = body
            .get("sizeInGBs")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(50);
        body.insert("sizeInGBs".into(), json!(size));
        body.insert("sizeInMBs".into(), json!(size * 1024));
        let defaults = json!({
            "vpusPerGB": 10,
            "isHydrated": true,
            "isAutoTuneEnabled": false,
            "autotunePolicies": [],
            "blockVolumeReplicas": [],
            "kmsKeyId": Value::Null,
            "volumeGroupId": Value::Null,
            "systemTags": {},
        });
        for (k, v) in obj(defaults) {
            if body.get(&k).is_none_or(Value::is_null) {
                body.insert(k, v);
            }
        }
        if body.get("displayName").is_none_or(Value::is_null) {
            body.insert(
                "displayName".into(),
                json!(format!(
                    "volume{}",
                    self.ocids.now().replace([':', '-', '.'], "")
                )),
            );
        }
    }

    fn assign_policy(
        &self,
        ctx: &RequestContext,
        region: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let policy = str_of(&input.body, "policyId");
        if !backup_policies(region).iter().any(|p| p["id"] == policy) {
            return Err(ocid::not_found("VolumeBackupPolicy", policy));
        }
        let asset = str_of(&input.body, "assetId");
        let assigned = self.ocids.all(ctx, &KINDS[BACKUP_ASSIGNMENT], None);
        if assigned.iter().any(|a| a["assetId"] == asset) {
            return Err(ocid::conflict(format!(
                "{asset} already has a backup policy"
            )));
        }
        let mut b = obj(input.body.clone());
        b.insert("timeCreated".into(), json!(self.ocids.now()));
        self.ocids
            .create(ctx, &KINDS[BACKUP_ASSIGNMENT], b)
            .map(one)
    }

    fn attach_vnic(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let instance = self.require(ctx, INSTANCE, str_of(&input.body, "instanceId"))?;
        let details = input.body["createVnicDetails"].clone();
        self.create_vnic(ctx, &instance, &details, false, &input.body)
            .map(one)
    }

    fn detach_vnic(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("vnicAttachmentId").unwrap_or_default();
        let att = self.ocids.get(ctx, &KINDS[VNIC_ATTACHMENT], id)?;
        let vnic = self.ocids.get(ctx, &KINDS[VNIC], str_of(&att, "vnicId"))?;
        if vnic["isPrimary"] == true {
            return Err(invalid("The primary VNIC cannot be detached"));
        }
        self.remove_vnic(ctx, &att).map(|()| OpOutput::empty(204))
    }

    /// Compute and block-storage operations; `None` for everything else.
    pub(crate) fn compute(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        let region = Ocids::region(ctx);
        Some(match op {
            "ListImages" => {
                let q = |k: &str| input.query(k);
                let custom = self.ocids.all(ctx, &KINDS[IMAGE], q("compartmentId"));
                let list: Vec<Value> = images(&region)
                    .into_iter()
                    .chain(custom)
                    .filter(|i| q("operatingSystem").is_none_or(|v| i["operatingSystem"] == v))
                    .filter(|i| {
                        q("operatingSystemVersion").is_none_or(|v| i["operatingSystemVersion"] == v)
                    })
                    .filter(|i| q("displayName").is_none_or(|v| i["displayName"] == v))
                    .collect();
                Ok(OpOutput::json(Value::Array(list)))
            }
            "GetImage" => self
                .image(ctx, input.param("imageId").unwrap_or_default())
                .map(one),
            "ListVolumeBackupPolicies" => {
                Ok(OpOutput::json(Value::Array(backup_policies(&region))))
            }
            "GetVolumeBackupPolicy" => {
                let id = input.param("policyId").unwrap_or_default();
                backup_policies(&region)
                    .into_iter()
                    .find(|p| p["id"] == id)
                    .map(one)
                    .ok_or_else(|| ocid::not_found("VolumeBackupPolicy", id))
            }
            "GetVolumeBackupPolicyAssetAssignment" => {
                let asset = input.query("assetId").unwrap_or_default();
                let list = self.ocids.all(ctx, &KINDS[BACKUP_ASSIGNMENT], None);
                Ok(OpOutput::json(Value::Array(
                    list.into_iter().filter(|a| a["assetId"] == asset).collect(),
                )))
            }
            "CreateVolumeBackupPolicyAssignment" => self.assign_policy(ctx, &region, input),
            "ListIpv6s" => Ok(OpOutput::json(json!([]))),
            "ListShapes" => Ok(OpOutput::json(Value::Array(shapes()))),
            "LaunchInstance" => self.launch(ctx, input),
            "TerminateInstance" => self.terminate(ctx, input),
            "InstanceAction" => {
                let id = input.param("instanceId").unwrap_or_default();
                let state = match input.query("action").unwrap_or_default() {
                    "STOP" | "SOFTSTOP" => "STOPPED",
                    "START" | "RESET" | "SOFTRESET" | "REBOOTMIGRATE" => "RUNNING",
                    a => return Some(Err(invalid(format!("Unknown action {a}")))),
                };
                self.ocids
                    .update(ctx, &KINDS[INSTANCE], id, &json!({"lifecycleState": state}))
                    .map(one)
            }
            "AttachVnic" => self.attach_vnic(ctx, input),
            "DetachVnic" => self.detach_vnic(ctx, input),
            "AttachVolume" => self.attach_volume(ctx, input),
            "CreateVolumeBackup" => self.back_up(ctx, input, VOLUME, "volumeId", VOLUME_BACKUP),
            "CreateBootVolumeBackup" => {
                self.back_up(ctx, input, BOOT_VOLUME, "bootVolumeId", BOOT_VOLUME_BACKUP)
            }
            "CreateVolume" => {
                let mut b = obj(input.body.clone());
                if let Err(e) = self.restore(ctx, &mut b) {
                    return Some(Err(e));
                }
                self.fill_volume(&mut b);
                self.ocids.create(ctx, &KINDS[VOLUME], b).map(one)
            }
            "DeleteVolume" | "DeleteBootVolume" => {
                let (k, field, ak) = if op == "DeleteVolume" {
                    (VOLUME, "volumeId", VOLUME_ATTACHMENT)
                } else {
                    (BOOT_VOLUME, "bootVolumeId", BOOT_VOLUME_ATTACHMENT)
                };
                let id = input.param(field).unwrap_or_default();
                if self
                    .ocids
                    .all(ctx, &KINDS[ak], None)
                    .iter()
                    .any(|a| a[field] == id)
                {
                    return Some(Err(ocid::conflict(format!(
                        "The volume {id} is attached and cannot be deleted."
                    ))));
                }
                for a in self.ocids.all(ctx, &KINDS[BACKUP_ASSIGNMENT], None) {
                    if a["assetId"] == id {
                        let _ = self
                            .ocids
                            .delete(ctx, &KINDS[BACKUP_ASSIGNMENT], str_of(&a, "id"));
                    }
                }
                self.ocids
                    .delete(ctx, &KINDS[k], id)
                    .map(|_| OpOutput::empty(204))
            }
            "DeleteSubnet" => {
                let id = input.param("subnetId").unwrap_or_default();
                if self
                    .ocids
                    .all(ctx, &KINDS[VNIC], None)
                    .iter()
                    .any(|v| v["subnetId"] == id)
                {
                    return Some(Err(ocid::conflict(format!(
                        "The Subnet {id} references the VNIC and cannot be deleted."
                    ))));
                }
                return None;
            }
            _ => {
                let name = ALIASES
                    .iter()
                    .find(|(a, _)| *a == op)
                    .map_or(op, |(_, s)| *s);
                if name == op {
                    return None;
                }
                let fill = |_: &Kind, _: &mut Map<String, Value>| Ok(());
                return self.ocids.serve(ctx, &KINDS, name, input, &fill);
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nth_ip_carries_into_higher_octets() {
        assert_eq!(nth_ip("10.0.1.0/24", 2), "10.0.1.2");
        assert_eq!(nth_ip("10.0.0.250/16", 10), "10.0.1.4");
    }
}
