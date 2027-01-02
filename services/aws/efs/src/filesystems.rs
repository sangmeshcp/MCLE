//! File systems, their settings and replication.

use crate::{add_tags, bad, described, error, location, page, text, Efs, Record, Tags};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Value};

const KIND: &str = "filesystem";

fn throughput(b: &Value, view: &mut Value) -> Result<(), CloudError> {
    if !b["ThroughputMode"].is_null() {
        view["ThroughputMode"] = b["ThroughputMode"].clone();
        if b["ThroughputMode"] != "provisioned" {
            if let Some(o) = view.as_object_mut() {
                o.remove("ProvisionedThroughputInMibps");
            }
        }
    }
    let mode = text(&view["ThroughputMode"]).to_string();
    if !["bursting", "provisioned", "elastic"].contains(&mode.as_str()) {
        return Err(bad("ThroughputMode is bursting, provisioned or elastic"));
    }
    match (&b["ProvisionedThroughputInMibps"], mode.as_str()) {
        (Value::Null, "provisioned") if view["ProvisionedThroughputInMibps"].is_null() => Err(bad(
            "provisioned throughput needs ProvisionedThroughputInMibps",
        )),
        (Value::Null, _) => Ok(()),
        (v, "provisioned") if v.as_f64().is_some_and(|n| n >= 1.0) => {
            view["ProvisionedThroughputInMibps"] = v.clone();
            Ok(())
        }
        _ => Err(bad(
            "ProvisionedThroughputInMibps is at least 1 and needs provisioned throughput",
        )),
    }
}

fn not_found(kind: &str, message: &str) -> CloudError {
    error(404, kind, message)
}

impl Efs {
    pub(crate) fn file_system(&self, ctx: &RequestContext, id: &str) -> Result<Record, CloudError> {
        let id = id.rsplit('/').next().unwrap_or_default();
        self.get(ctx, None, KIND, id).ok_or_else(|| {
            not_found(
                "FileSystemNotFound",
                &format!("File system '{id}' does not exist."),
            )
        })
    }

    fn view(&self, ctx: &RequestContext, r: &Record) -> Value {
        let mut out = described(r);
        let id = &r.view["FileSystemId"];
        let targets = self
            .all(ctx, "mounttarget")
            .iter()
            .filter(|(_, m)| m.view["FileSystemId"] == *id)
            .count();
        out["NumberOfMountTargets"] = json!(targets);
        out
    }

    fn save_fs(&self, ctx: &RequestContext, r: &Record) -> Result<(), CloudError> {
        self.put(ctx, None, KIND, text(&r.view["FileSystemId"]), r)
    }

    /// A new file system in `region`.
    fn new_file_system(
        &self,
        ctx: &RequestContext,
        region: &str,
        b: &Value,
        token: &str,
    ) -> Result<Record, CloudError> {
        let (account, _) = location(ctx);
        let performance = b["PerformanceMode"].as_str().unwrap_or("generalPurpose");
        if !["generalPurpose", "maxIO"].contains(&performance) {
            return Err(bad("PerformanceMode is generalPurpose or maxIO"));
        }
        let id = self.id("fs");
        let zone = b["AvailabilityZoneName"].as_str();
        if zone.is_some_and(|z| !z.starts_with(region) || z.len() != region.len() + 1) {
            return Err(bad("AvailabilityZoneName is not a zone of this region"));
        }
        let encrypted = b["Encrypted"] == true || !b["KmsKeyId"].is_null();
        let mut view = json!({
            "OwnerId": account, "FileSystemId": id, "CreationToken": token,
            "FileSystemArn": format!("arn:aws:elasticfilesystem:{region}:{account}:file-system/{id}"),
            "CreationTime": self.now(), "LifeCycleState": "available",
            "SizeInBytes": {"Value": 6144, "ValueInStandard": 6144, "ValueInIA": 0,
                "ValueInArchive": 0},
            "PerformanceMode": performance, "Encrypted": encrypted,
            "ThroughputMode": "bursting",
            "FileSystemProtection": {"ReplicationOverwriteProtection": "ENABLED"},
        });
        throughput(b, &mut view)?;
        if encrypted {
            let key = b["KmsKeyId"]
                .as_str()
                .unwrap_or("alias/aws/elasticfilesystem");
            view["KmsKeyId"] = match key.starts_with("arn:") {
                true => json!(key),
                false => json!(format!("arn:aws:kms:{region}:{account}:key/{key}")),
            };
        }
        if let Some(zone) = zone {
            view["AvailabilityZoneName"] = json!(zone);
        }
        let mut tags = Tags::new();
        add_tags(&mut tags, &b["Tags"])?;
        let mut r = Record {
            view,
            tags,
            ..Record::default()
        };
        if b["Backup"] == true || (zone.is_some() && b["Backup"] != false) {
            r.settings.insert("backup".into(), json!("ENABLED"));
        }
        self.put(ctx, Some(region), KIND, &id, &r)?;
        Ok(r)
    }

    fn create(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let token = text(&b["CreationToken"]);
        if token.is_empty() || token.len() > 64 {
            return Err(bad("CreationToken is 1 to 64 characters"));
        }
        let made = self
            .all(ctx, KIND)
            .into_iter()
            .find(|(_, r)| r.view["CreationToken"] == token);
        if let Some((id, _)) = made {
            let code = "FileSystemAlreadyExists";
            return Err(error(
                409,
                code,
                format!("File system '{id}' already exists with creation token '{token}'"),
            )
            .with_details(json!({ "ErrorCode": code, "FileSystemId": id })));
        }
        let (_, region) = location(ctx);
        let r = self.new_file_system(ctx, &region, b, token)?;
        Ok(self.view(ctx, &r))
    }

    fn describe(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.query("FileSystemId");
        let token = input.query("CreationToken");
        if let Some(id) = id {
            self.file_system(ctx, id)?;
        }
        let items = self
            .all(ctx, KIND)
            .into_iter()
            .filter(|(k, r)| {
                id.is_none_or(|id| id.ends_with(k.as_str()))
                    && token.is_none_or(|t| r.view["CreationToken"] == t)
            })
            .map(|(k, r)| (k, self.view(ctx, &r)))
            .collect();
        let (list, next) = page(input, "MaxItems", "Marker", items)?;
        let mut out = json!({ "FileSystems": list });
        if let Some(m) = input.query("Marker") {
            out["Marker"] = json!(m);
        }
        if let Some(next) = next {
            out["NextMarker"] = json!(next);
        }
        Ok(out)
    }

    pub(crate) fn file_system_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<Value, CloudError>> {
        let id = input.param("FileSystemId").unwrap_or_default();
        Some(match op {
            "CreateFileSystem" => self.create(ctx, &input.body),
            "DescribeFileSystems" => self.describe(ctx, input),
            "CreateReplicationConfiguration" => self.replicate(ctx, input),
            "DescribeReplicationConfigurations" => self.describe_replications(ctx, input),
            "DeleteReplicationConfiguration" => self.stop_replication(ctx, input),
            "UpdateFileSystem"
            | "DeleteFileSystem"
            | "UpdateFileSystemProtection"
            | "PutFileSystemPolicy"
            | "DescribeFileSystemPolicy"
            | "DeleteFileSystemPolicy"
            | "PutLifecycleConfiguration"
            | "DescribeLifecycleConfiguration"
            | "PutBackupPolicy"
            | "DescribeBackupPolicy" => self
                .file_system(ctx, id)
                .and_then(|r| self.change(ctx, op, r, &input.body)),
            _ => return None,
        })
    }

    fn change(
        &self,
        ctx: &RequestContext,
        op: &str,
        mut r: Record,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = text(&r.view["FileSystemId"]).to_string();
        let out = match op {
            "UpdateFileSystem" => {
                throughput(b, &mut r.view)?;
                self.view(ctx, &r)
            }
            "DeleteFileSystem" => {
                if self.view(ctx, &r)["NumberOfMountTargets"] != 0 {
                    return Err(error(
                        409,
                        "FileSystemInUse",
                        format!("File system '{id}' has mount targets"),
                    ));
                }
                if r.settings.contains_key("replication") {
                    return Err(bad("delete the replication configuration first"));
                }
                for (ap, a) in self.all(ctx, "accesspoint") {
                    if a.view["FileSystemId"] == id.as_str() {
                        self.delete(ctx, "accesspoint", &ap);
                    }
                }
                self.delete(ctx, KIND, &id);
                return Ok(json!({}));
            }
            "UpdateFileSystemProtection" => {
                let value = text(&b["ReplicationOverwriteProtection"]);
                if !["ENABLED", "DISABLED"].contains(&value) {
                    return Err(bad("ReplicationOverwriteProtection is ENABLED or DISABLED"));
                }
                if r.view["FileSystemProtection"]["ReplicationOverwriteProtection"] == "REPLICATING"
                {
                    return Err(error(
                        409,
                        "ReplicationAlreadyExists",
                        "the file system is a replication destination",
                    ));
                }
                r.view["FileSystemProtection"]["ReplicationOverwriteProtection"] = json!(value);
                json!({ "ReplicationOverwriteProtection": value })
            }
            "PutFileSystemPolicy" => {
                let policy = text(&b["Policy"]);
                let parsed: Option<Value> = serde_json::from_str(policy).ok();
                if parsed.is_none_or(|p| p["Statement"].is_null()) {
                    return Err(error(
                        400,
                        "InvalidPolicyException",
                        "Policy is not a policy document",
                    ));
                }
                r.settings.insert("policy".into(), json!(policy));
                json!({ "FileSystemId": id, "Policy": policy })
            }
            "DescribeFileSystemPolicy" => match r.settings.get("policy") {
                Some(policy) => return Ok(json!({ "FileSystemId": id, "Policy": policy })),
                None => return Err(not_found("PolicyNotFound", "the file system has no policy")),
            },
            "DeleteFileSystemPolicy" => {
                r.settings.remove("policy");
                json!({})
            }
            "PutLifecycleConfiguration" => {
                let policies = b["LifecyclePolicies"]
                    .as_array()
                    .filter(|p| p.len() <= 3)
                    .ok_or_else(|| bad("LifecyclePolicies takes at most 3 policies"))?;
                if policies
                    .iter()
                    .any(|p| p.as_object().is_none_or(|o| o.len() != 1))
                {
                    return Err(bad("each lifecycle policy sets one transition"));
                }
                r.settings.insert("lifecycle".into(), json!(policies));
                json!({ "LifecyclePolicies": policies })
            }
            "DescribeLifecycleConfiguration" => {
                let policies = r.settings.get("lifecycle").cloned();
                return Ok(json!({ "LifecyclePolicies": policies.unwrap_or(json!([])) }));
            }
            "PutBackupPolicy" => {
                let status = text(&b["BackupPolicy"]["Status"]);
                if !["ENABLED", "DISABLED"].contains(&status) {
                    return Err(bad("Status is ENABLED or DISABLED"));
                }
                r.settings.insert("backup".into(), json!(status));
                json!({ "BackupPolicy": { "Status": status } })
            }
            _ => {
                return match r.settings.get("backup") {
                    Some(status) => Ok(json!({ "BackupPolicy": { "Status": status } })),
                    None => Err(not_found(
                        "PolicyNotFound",
                        "the file system has no backup policy",
                    )),
                }
            }
        };
        self.save_fs(ctx, &r)?;
        Ok(out)
    }

    fn replicate(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.param("SourceFileSystemId").unwrap_or_default();
        let mut source = self.file_system(ctx, id)?;
        if source.settings.contains_key("replication")
            || source.view["FileSystemProtection"]["ReplicationOverwriteProtection"]
                == "REPLICATING"
        {
            return Err(error(
                409,
                "ConflictException",
                "the file system is already replicating",
            ));
        }
        let destinations = input.body["Destinations"]
            .as_array()
            .filter(|d| d.len() == 1)
            .ok_or_else(|| bad("Destinations takes one destination"))?;
        let d = &destinations[0];
        if !d["FileSystemId"].is_null() || !d["RoleArn"].is_null() {
            return Err(bad(
                "MCLE replicates only to a new file system of the same account",
            ));
        }
        let (account, here) = location(ctx);
        let zone = d["AvailabilityZoneName"].as_str();
        let region = d["Region"]
            .as_str()
            .or_else(|| zone.map(|z| &z[..z.len().saturating_sub(1)]))
            .ok_or_else(|| bad("a destination needs Region or AvailabilityZoneName"))?;
        let mut b = json!({
            "PerformanceMode": source.view["PerformanceMode"], "Encrypted": true,
        });
        for member in ["KmsKeyId", "AvailabilityZoneName"] {
            b[member] = d[member].clone();
        }
        let mut copy = self.new_file_system(ctx, region, &b, &self.id("replica"))?;
        copy.view["FileSystemProtection"]["ReplicationOverwriteProtection"] = json!("REPLICATING");
        let copy_id = text(&copy.view["FileSystemId"]).to_string();
        self.put(ctx, Some(region), KIND, &copy_id, &copy)?;
        let arn = text(&source.view["FileSystemArn"]).to_string();
        let replication = json!({
            "SourceFileSystemId": source.view["FileSystemId"], "SourceFileSystemArn": arn,
            "OriginalSourceFileSystemArn": arn, "SourceFileSystemRegion": here,
            "SourceFileSystemOwnerId": account, "CreationTime": self.now(),
            "Destinations": [{"Status": "ENABLED", "FileSystemId": copy_id, "Region": region,
                "OwnerId": account}],
        });
        source
            .settings
            .insert("replication".into(), replication.clone());
        self.save_fs(ctx, &source)?;
        Ok(replication)
    }

    fn describe_replications(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let wanted = input.query("FileSystemId");
        let items: Vec<(String, Value)> = self
            .all(ctx, KIND)
            .into_iter()
            .filter_map(|(k, mut r)| Some((k, r.settings.remove("replication")?)))
            .filter(|(k, v)| {
                wanted.is_none_or(|w| {
                    w.ends_with(k.as_str()) || v["Destinations"][0]["FileSystemId"] == w
                })
            })
            .collect();
        if let Some(w) = wanted {
            if items.is_empty() {
                return Err(not_found(
                    "ReplicationNotFound",
                    &format!("no replication configuration for {w}"),
                ));
            }
        }
        let (list, next) = page(input, "MaxResults", "NextToken", items)?;
        let mut out = json!({ "Replications": list });
        if let Some(next) = next {
            out["NextToken"] = json!(next);
        }
        Ok(out)
    }

    fn stop_replication(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let id = input.param("SourceFileSystemId").unwrap_or_default();
        let mut source = self.file_system(ctx, id)?;
        let Some(replication) = source.settings.remove("replication") else {
            return Err(not_found(
                "ReplicationNotFound",
                "the file system is not replicating",
            ));
        };
        let d = &replication["Destinations"][0];
        let region = text(&d["Region"]);
        let copy_id = text(&d["FileSystemId"]);
        if let Some(mut copy) = self.get(ctx, Some(region), KIND, copy_id) {
            copy.view["FileSystemProtection"]["ReplicationOverwriteProtection"] = json!("ENABLED");
            self.put(ctx, Some(region), KIND, copy_id, &copy)?;
        }
        self.save_fs(ctx, &source)?;
        Ok(json!({}))
    }
}
