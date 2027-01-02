#![forbid(unsafe_code)]
//! Filestore: instances, snapshots and backups as a control plane. No NFS is served.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{self, invalid, precondition, Kind, Records, Rules};
use mcle_cloud_gcp::ts;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use std::sync::Arc;

const PACKAGE: &str = "google.cloud.filestore.v1";

static INSTANCE: Kind = Kind {
    collection: "instances",
    id_query: "instanceId",
    lro: Some("Instance"),
    output_only: &[
        "state",
        "statusMessage",
        "createTime",
        "etag",
        "capacityStepSizeGb",
        "minCapacityGb",
        "maxCapacityGb",
        "suspensionReasons",
        "performanceLimits",
    ],
    immutable: &["tier", "networks", "kmsKeyName", "protocol"],
    timestamps: false,
};

static SNAPSHOT: Kind = Kind {
    collection: "snapshots",
    id_query: "snapshotId",
    lro: Some("Snapshot"),
    output_only: &["state", "createTime", "filesystemUsedBytes"],
    immutable: &[],
    timestamps: false,
};

static BACKUP: Kind = Kind {
    collection: "backups",
    id_query: "backupId",
    lro: Some("Backup"),
    output_only: &[
        "state",
        "createTime",
        "capacityGb",
        "storageBytes",
        "downloadBytes",
        "sourceInstanceTier",
        "fileSystemProtocol",
    ],
    immutable: &["sourceInstance", "sourceFileShare", "kmsKey"],
    timestamps: false,
};

/// What a service tier allows.
struct Tier {
    /// The capacity of the file share, in GB.
    min: i64,
    max: i64,
    /// Whether the instance lives in a region rather than a zone.
    regional: bool,
    snapshots: bool,
    /// Basic instances grow and never shrink.
    shrinks: bool,
}

fn tier(name: &str) -> Option<Tier> {
    let t = |min, max, regional, snapshots, shrinks| Tier {
        min,
        max,
        regional,
        snapshots,
        shrinks,
    };
    Some(match name {
        "STANDARD" | "BASIC_HDD" => t(1024, 65_434, false, false, false),
        "PREMIUM" | "BASIC_SSD" => t(2560, 65_434, false, false, false),
        "HIGH_SCALE_SSD" => t(10_240, 102_400, false, true, true),
        "ZONAL" => t(1024, 102_400, false, true, true),
        "REGIONAL" => t(1024, 102_400, true, true, true),
        "ENTERPRISE" => t(1024, 10_240, true, true, true),
        _ => return None,
    })
}

/// `us-central1-a` is a zone, `us-central1` a region.
fn is_zone(location: &str) -> bool {
    location.split('-').count() == 3
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.parse().ok())
}

fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    }
}

fn location(name: &str) -> &str {
    name.split('/').nth(3).unwrap_or_default()
}

struct Filestore {
    records: Records,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Filestore {
        records: Records::new(host, "gcp-file", "gcp-file-operations", PACKAGE),
        host: host.clone(),
    })
}

impl Filestore {
    fn check_export(options: &Value) -> Result<(), CloudError> {
        for rule in options.as_array().into_iter().flatten() {
            for (field, allowed) in [
                (
                    "accessMode",
                    ["ACCESS_MODE_UNSPECIFIED", "READ_ONLY", "READ_WRITE"],
                ),
                (
                    "squashMode",
                    ["SQUASH_MODE_UNSPECIFIED", "NO_ROOT_SQUASH", "ROOT_SQUASH"],
                ),
            ] {
                if rule[field].as_str().is_some_and(|v| !allowed.contains(&v)) {
                    return Err(invalid(format!("Invalid nfsExportOptions.{field}.")));
                }
            }
            if rule["squashMode"] != "ROOT_SQUASH"
                && (present(&rule["anonUid"]) || present(&rule["anonGid"]))
            {
                return Err(invalid("anonUid and anonGid apply to ROOT_SQUASH only."));
            }
        }
        Ok(())
    }

    /// The tier and file share of an instance about to be stored.
    fn check_instance(name: &str, body: &Value) -> Result<(), CloudError> {
        for field in [
            "replication",
            "directoryServices",
            "kmsKeyName",
            "performanceConfig",
        ] {
            if present(&body[field]) {
                return Err(invalid(format!("MCLE does not support {field}.")));
            }
        }
        let tier_name = body["tier"].as_str().unwrap_or_default();
        let tier = tier(tier_name).ok_or_else(|| invalid("A valid tier is required."))?;
        let place = location(name);
        if tier.regional == is_zone(place) {
            return Err(invalid(format!(
                "{tier_name} instances are created in a {}.",
                if tier.regional { "region" } else { "zone" }
            )));
        }
        let shares = body["fileShares"].as_array().map(Vec::as_slice);
        let Some([share]) = shares else {
            return Err(invalid("An instance has exactly one file share."));
        };
        let id = share["name"].as_str().unwrap_or_default();
        let named = (1..=64).contains(&id.len())
            && id.starts_with(|c: char| c.is_ascii_alphabetic())
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && (!tier_name.starts_with("BASIC") || id.len() <= 16);
        if !named {
            return Err(invalid(format!("Invalid file share name '{id}'.")));
        }
        if !int(&share["capacityGb"]).is_some_and(|c| (tier.min..=tier.max).contains(&c)) {
            return Err(invalid(format!(
                "The capacity of a {tier_name} file share is {} to {} GB.",
                tier.min, tier.max
            )));
        }
        Self::check_export(&share["nfsExportOptions"])?;
        if present(&share["sourceBackupdrBackup"]) {
            return Err(invalid("MCLE does not support Backup and DR sources."));
        }
        Ok(())
    }

    fn check_source(
        &self,
        sb: &SandboxId,
        backup: &str,
        capacity: Option<i64>,
    ) -> Result<(), CloudError> {
        let found = self.records.require(sb, backup)?;
        if int(&found["capacityGb"]) > capacity {
            return Err(precondition(
                "The file share is smaller than the one the backup was taken from.",
            ));
        }
        Ok(())
    }

    fn check_networks(&self, body: &mut Value) -> Result<(), CloudError> {
        let Some([network]) = body["networks"].as_array_mut().map(Vec::as_mut_slice) else {
            return Err(invalid("An instance has exactly one network."));
        };
        if !present(&network["network"]) {
            return Err(invalid("networks.network is required."));
        }
        if present(&network["pscConfig"]) || network["connectMode"] == "PRIVATE_SERVICE_CONNECT" {
            return Err(invalid("MCLE does not support Private Service Connect."));
        }
        let range = network["reservedIpRange"].as_str().unwrap_or_default();
        // The address is the second of the reserved range; a named range or none gets one of ours.
        let base = match range.split_once('/') {
            Some((ip, _)) => u32::from(
                ip.parse::<Ipv4Addr>()
                    .map_err(|_| invalid("reservedIpRange is not a CIDR block."))?,
            ),
            None => {
                let n = u32::from_str_radix(&self.host.ids.hex(2), 16).unwrap_or_default();
                u32::from(Ipv4Addr::new(10, 0, 0, 0)) + (n << 3)
            }
        };
        network["ipAddresses"] = json!([Ipv4Addr::from(base.saturating_add(2)).to_string()]);
        Ok(())
    }

    fn snapshot_parent(&self, sb: &SandboxId, snapshot: &str) -> Result<(), CloudError> {
        let instance = snapshot.split('/').take(6).collect::<Vec<_>>().join("/");
        let found = self.records.require(sb, &instance)?;
        match tier(found["tier"].as_str().unwrap_or_default()) {
            Some(t) if t.snapshots => Ok(()),
            _ => Err(precondition("This service tier has no snapshots.")),
        }
    }

    fn check_backup(&self, sb: &SandboxId, name: &str, body: &mut Value) -> Result<(), CloudError> {
        if present(&body["kmsKey"]) {
            return Err(invalid("MCLE does not support kmsKey."));
        }
        if is_zone(location(name)) {
            return Err(invalid("Backups are created in a region."));
        }
        let source = body["sourceInstance"].as_str().unwrap_or_default();
        if source.split('/').count() != 6 || !source.contains("/instances/") {
            return Err(invalid("sourceInstance must name a Filestore instance."));
        }
        let instance = self.records.require(sb, source)?;
        let share = &instance["fileShares"][0];
        if share["name"] != body["sourceFileShare"] {
            return Err(invalid("sourceFileShare is not a share of the instance."));
        }
        body["capacityGb"] = json!(share["capacityGb"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| share["capacityGb"].to_string()));
        body["sourceInstanceTier"] = instance["tier"].clone();
        body["fileSystemProtocol"] = instance["protocol"].clone();
        Ok(())
    }

    /// `restore` and `revert`, which would change the data an instance holds.
    fn reload(
        &self,
        ctx: &RequestContext,
        name: &str,
        verb: &str,
        body: &Value,
    ) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let _guard = self.records.lock();
        let mut instance = self.records.require(sb, name)?;
        if verb == "restore" {
            if body["fileShare"] != instance["fileShares"][0]["name"] {
                return Err(invalid("fileShare is not a share of the instance."));
            }
            let backup = body["sourceBackup"].as_str().unwrap_or_default();
            if backup.is_empty() {
                return Err(invalid("sourceBackup is required."));
            }
            self.check_source(sb, backup, int(&instance["fileShares"][0]["capacityGb"]))?;
        } else {
            let id = body["targetSnapshotId"].as_str().unwrap_or_default();
            self.records
                .require(sb, &format!("{name}/snapshots/{id}"))?;
        }
        instance["@type"] = json!(format!("type.googleapis.com/{PACKAGE}.Instance"));
        self.records
            .operation(sb, name, verb, instance)
            .map(OpOutput::json)
    }
}

impl Rules for Filestore {
    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        aip::check_id(name.rsplit('/').next().unwrap_or_default())?;
        let sb = &ctx.sandbox;
        match kind.collection {
            "instances" => {
                Self::check_instance(name, body)?;
                let share = &body["fileShares"][0];
                if let Some(backup) = share["sourceBackup"].as_str().filter(|s| !s.is_empty()) {
                    self.check_source(sb, backup, int(&share["capacityGb"]))?;
                }
                self.check_networks(body)?;
                if body["protocol"].is_null() {
                    body["protocol"] = json!("NFS_V3");
                }
                body["etag"] = json!(self.host.ids.hex(16));
            }
            "snapshots" => self.snapshot_parent(sb, name)?,
            _ => self.check_backup(sb, name, body)?,
        }
        body["createTime"] = json!(ts(self.host.clock.now()));
        body["state"] = json!("READY");
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        if kind.collection != "instances" {
            return Ok(());
        }
        Self::check_instance(name, new)?;
        let share = |v: &Value| v["fileShares"][0].clone();
        if share(old)["name"] != share(new)["name"] {
            return Err(invalid("A file share cannot be renamed."));
        }
        let tier = tier(new["tier"].as_str().unwrap_or_default());
        if tier.is_some_and(|t| !t.shrinks)
            && int(&share(new)["capacityGb"]) < int(&share(old)["capacityGb"])
        {
            return Err(invalid(
                "The capacity of a Basic tier file share cannot be reduced.",
            ));
        }
        new["etag"] = json!(self.host.ids.hex(16));
        Ok(())
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        if kind.collection != "instances" {
            return Ok(());
        }
        let sb = &ctx.sandbox;
        if self.records.require(sb, name)?["deletionProtectionEnabled"] == true {
            return Err(precondition(
                "The instance is protected from deletion; turn deletionProtectionEnabled off.",
            ));
        }
        let snapshots = self.records.list(sb, &format!("{name}/snapshots"));
        if !snapshots.is_empty() && input.query("force") != Some("true") {
            return Err(precondition(
                "The instance has snapshots; delete them or set force.",
            ));
        }
        for (snapshot, _) in snapshots {
            self.records.remove(sb, &snapshot);
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Filestore {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let op = meta.name;
        if op.starts_with("projects.locations.operations.") {
            return self.records.operations_op(ctx, op, &input);
        }
        let mut segments = op.rsplit('.');
        let verb = segments.next().unwrap_or_default();
        let collection = segments.next().unwrap_or_default();
        if matches!(verb, "restore" | "revert") {
            return self.reload(ctx, &aip::name_of(op, &input), verb, &input.body);
        }
        let kind = [&INSTANCE, &SNAPSHOT, &BACKUP]
            .into_iter()
            .find(|k| k.collection == collection)
            .ok_or_else(|| CloudError::not_implemented("file", op))?;
        self.records.serve(ctx, op, &input, kind, self)
    }
}
