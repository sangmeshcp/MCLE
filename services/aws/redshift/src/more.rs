//! Security groups, snapshot copy, audit logging, default parameters and temporary credentials.

use crate::{
    arn, fault, invalid, list, location, only, page, required, tagged_like, tags_of, text,
    Redshift, CLUSTER, DEFAULTS, FAMILIES,
};
use mcle_sdk::{CloudError, RequestContext};
use serde_json::{json, Map, Value};

pub(crate) const SECURITY: &str = "securitygroup";
pub(crate) const GRANT: &str = "snapshotcopygrant";
const LOG_TYPES: [&str; 3] = ["connectionlog", "userlog", "useractivitylog"];

fn retention(body: &Value, k: &str, min: i64, max: i64) -> Result<Option<i64>, CloudError> {
    match text(body, k) {
        "" => Ok(None),
        n => n
            .parse()
            .ok()
            .filter(|n| *n == -1 && min < 0 || (min.max(1)..=max).contains(n))
            .map(Some)
            .ok_or_else(|| {
                fault(
                    "InvalidRetentionPeriodFault",
                    400,
                    format!("{k} is not in the allowed range."),
                )
            }),
    }
}

impl Redshift {
    fn security_group(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, SECURITY, &name.to_ascii_lowercase())
            .ok_or_else(|| {
                fault(
                    "ClusterSecurityGroupNotFound",
                    404,
                    format!("Cluster security group {name} not found."),
                )
            })
    }

    fn security_groups(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        if op == "DescribeClusterSecurityGroups" {
            let all = match text(body, "ClusterSecurityGroupName") {
                "" => self.all(ctx, SECURITY),
                name => vec![self.security_group(ctx, name)?],
            };
            let all = all.into_iter().filter(|g| tagged_like(g, body)).collect();
            return page(all, "ClusterSecurityGroups", body);
        }
        let name = required(body, "ClusterSecurityGroupName")?.to_ascii_lowercase();
        if op == "CreateClusterSecurityGroup" {
            if name == "default" || self.get(ctx, SECURITY, &name).is_some() {
                return Err(fault(
                    "ClusterSecurityGroupAlreadyExists",
                    400,
                    "Cluster security group already exists",
                ));
            }
            if name.len() > 255 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err(invalid("ClusterSecurityGroupName is not valid."));
            }
            let mut tags = Vec::new();
            tags_of(body, &mut tags)?;
            let group = json!({
                "ClusterSecurityGroupName": name,
                "Description": required(body, "Description")?,
                "EC2SecurityGroups": [], "IPRanges": [], "Tags": tags,
            });
            self.put(ctx, SECURITY, &name, &group)?;
            return Ok(json!({ "ClusterSecurityGroup": group }));
        }
        let mut group = self.security_group(ctx, &name)?;
        if op == "DeleteClusterSecurityGroup" {
            self.remove(ctx, SECURITY, &name);
            return Ok(json!({}));
        }
        let cidr = text(body, "CIDRIP");
        let ec2 = text(body, "EC2SecurityGroupName");
        let owner = text(body, "EC2SecurityGroupOwnerId");
        let (member, rule) = match (cidr, ec2, owner) {
            (c, "", "") if !c.is_empty() => {
                let valid = c.split_once('/').is_some_and(|(ip, bits)| {
                    ip.parse::<std::net::Ipv4Addr>().is_ok()
                        && bits.parse::<u8>().is_ok_and(|b| b <= 32)
                });
                if !valid {
                    return Err(invalid("CIDRIP is not a CIDR block."));
                }
                ("IPRanges", json!({"Status": "authorized", "CIDRIP": c}))
            }
            ("", e, o) if !e.is_empty() && !o.is_empty() => (
                "EC2SecurityGroups",
                json!({
                    "Status": "authorized",
                    "EC2SecurityGroupName": e,
                    "EC2SecurityGroupOwnerId": o,
                }),
            ),
            _ => {
                return Err(fault(
                    "InvalidParameterCombination",
                    400,
                    "Give CIDRIP, or EC2SecurityGroupName with EC2SecurityGroupOwnerId.",
                ))
            }
        };
        let mut rules = group[member].as_array().cloned().unwrap_or_default();
        let at = rules.iter().position(|r| *r == rule);
        if op == "AuthorizeClusterSecurityGroupIngress" {
            if at.is_some() {
                return Err(fault(
                    "AuthorizationAlreadyExists",
                    400,
                    "The rule is already authorized.",
                ));
            }
            rules.push(rule);
        } else {
            rules.remove(at.ok_or_else(|| {
                fault("AuthorizationNotFound", 404, "The rule is not authorized.")
            })?);
        }
        group[member] = Value::Array(rules);
        self.put(ctx, SECURITY, &name, &group)?;
        Ok(json!({ "ClusterSecurityGroup": group }))
    }

    fn copy_grants(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let missing = |name: &str| {
            fault(
                "SnapshotCopyGrantNotFoundFault",
                400,
                format!("Snapshot copy grant {name} not found."),
            )
        };
        if op == "DescribeSnapshotCopyGrants" {
            let all = match text(body, "SnapshotCopyGrantName") {
                "" => self.all(ctx, GRANT),
                name => vec![self.get(ctx, GRANT, name).ok_or_else(|| missing(name))?],
            };
            let all = all.into_iter().filter(|g| tagged_like(g, body)).collect();
            return page(all, "SnapshotCopyGrants", body);
        }
        let name = required(body, "SnapshotCopyGrantName")?.to_string();
        if op == "DeleteSnapshotCopyGrant" {
            self.get(ctx, GRANT, &name).ok_or_else(|| missing(&name))?;
            let used = self
                .all(ctx, CLUSTER)
                .iter()
                .any(|c| c["ClusterSnapshotCopyStatus"]["SnapshotCopyGrantName"] == name.as_str());
            if used {
                return Err(fault(
                    "InvalidSnapshotCopyGrantStateFault",
                    400,
                    "The grant is used by a cluster.",
                ));
            }
            self.remove(ctx, GRANT, &name);
            return Ok(json!({}));
        }
        if self.get(ctx, GRANT, &name).is_some() {
            return Err(fault(
                "SnapshotCopyGrantAlreadyExistsFault",
                400,
                "Snapshot copy grant already exists",
            ));
        }
        let mut tags = Vec::new();
        tags_of(body, &mut tags)?;
        let key = match text(body, "KmsKeyId") {
            "" => {
                let (account, region) = location(ctx);
                format!("arn:aws:kms:{region}:{account}:alias/aws/redshift")
            }
            k => k.to_string(),
        };
        let grant = json!({"SnapshotCopyGrantName": name, "KmsKeyId": key, "Tags": tags});
        self.put(ctx, GRANT, &name, &grant)?;
        Ok(json!({ "SnapshotCopyGrant": grant }))
    }

    fn snapshot_copy(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let id = text(&cluster, "ClusterIdentifier").to_string();
        let enabled = cluster["ClusterSnapshotCopyStatus"].is_object();
        match op {
            "EnableSnapshotCopy" => {
                if enabled {
                    return Err(fault(
                        "SnapshotCopyAlreadyEnabledFault",
                        400,
                        "Snapshot copy is already enabled.",
                    ));
                }
                let region = required(body, "DestinationRegion")?;
                let shaped = region.matches('-').count() >= 2
                    && region
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-');
                if !shaped || region == location(ctx).1 {
                    return Err(fault(
                        "UnknownSnapshotCopyRegionFault",
                        404,
                        "The destination must be another region.",
                    ));
                }
                let mut status = json!({
                    "DestinationRegion": region,
                    "RetentionPeriod": retention(body, "RetentionPeriod", 1, 35)?.unwrap_or(7),
                    "ManualSnapshotRetentionPeriod":
                        retention(body, "ManualSnapshotRetentionPeriod", -1, 3653)?.unwrap_or(-1),
                });
                if let Some(grant) = body.get("SnapshotCopyGrantName").and_then(Value::as_str) {
                    if self.get(ctx, GRANT, grant).is_none() {
                        return Err(fault(
                            "SnapshotCopyGrantNotFoundFault",
                            400,
                            format!("Snapshot copy grant {grant} not found."),
                        ));
                    }
                    status["SnapshotCopyGrantName"] = json!(grant);
                }
                cluster["ClusterSnapshotCopyStatus"] = status;
            }
            "DisableSnapshotCopy" => {
                if !enabled {
                    return Err(fault(
                        "SnapshotCopyAlreadyDisabledFault",
                        400,
                        "Snapshot copy is not enabled.",
                    ));
                }
                if let Some(o) = cluster.as_object_mut() {
                    o.remove("ClusterSnapshotCopyStatus");
                }
            }
            _ => {
                if !enabled {
                    return Err(fault(
                        "SnapshotCopyDisabledFault",
                        400,
                        "Snapshot copy is not enabled.",
                    ));
                }
                let (k, min, max) = if text(body, "Manual") == "true" {
                    ("ManualSnapshotRetentionPeriod", -1, 3653)
                } else {
                    ("RetentionPeriod", 1, 35)
                };
                let days = retention(body, "RetentionPeriod", min, max)?.ok_or_else(|| {
                    fault("MissingParameter", 400, "RetentionPeriod is required.")
                })?;
                cluster["ClusterSnapshotCopyStatus"][k] = json!(days);
            }
        }
        self.put(ctx, CLUSTER, &id, &cluster)?;
        Ok(json!({ "Cluster": cluster }))
    }

    fn logging(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let id = text(&cluster, "ClusterIdentifier").to_string();
        let off = json!({"LoggingEnabled": false});
        match op {
            "EnableLogging" => {
                only(
                    body,
                    &[
                        "ClusterIdentifier",
                        "BucketName",
                        "S3KeyPrefix",
                        "LogDestinationType",
                        "LogExports",
                    ],
                )?;
                // Decoded as an array, or as `{member: ..}`.
                let exports = match body["LogExports"].as_array() {
                    Some(a) => a.clone(),
                    None => list(body, "LogExports", "member"),
                };
                if exports
                    .iter()
                    .any(|e| !e.as_str().is_some_and(|e| LOG_TYPES.contains(&e)))
                {
                    return Err(invalid("LogExports holds an unknown log type."));
                }
                let mut status = match text(body, "LogDestinationType") {
                    "" | "s3" => {
                        let mut s = json!({
                            "LoggingEnabled": true,
                            "BucketName": required(body, "BucketName")?,
                            "LogDestinationType": "s3",
                        });
                        if !text(body, "S3KeyPrefix").is_empty() {
                            s["S3KeyPrefix"] = body["S3KeyPrefix"].clone();
                        }
                        s
                    }
                    "cloudwatch" => {
                        if exports.is_empty() {
                            return Err(fault(
                                "MissingParameter",
                                400,
                                "LogExports is required for cloudwatch.",
                            ));
                        }
                        json!({"LoggingEnabled": true, "LogDestinationType": "cloudwatch"})
                    }
                    other => {
                        return Err(invalid(format!("MCLE does not log to {other}.")));
                    }
                };
                if !exports.is_empty() {
                    status["LogExports"] = Value::Array(exports);
                }
                cluster["Logging"] = status;
            }
            "DisableLogging" => {
                only(body, &["ClusterIdentifier"])?;
                if let Some(o) = cluster.as_object_mut() {
                    o.remove("Logging");
                }
            }
            _ => return Ok(cluster.get("Logging").cloned().unwrap_or(off)),
        }
        self.put(ctx, CLUSTER, &id, &cluster)?;
        Ok(cluster.get("Logging").cloned().unwrap_or(off))
    }

    fn credentials(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        only(
            body,
            &[
                "ClusterIdentifier",
                "DbUser",
                "DbName",
                "DurationSeconds",
                "AutoCreate",
                "DbGroups",
            ],
        )?;
        self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let user = required(body, "DbUser")?;
        if user.len() > 128 || user.eq_ignore_ascii_case("public") || user.contains([':', '/']) {
            return Err(invalid("DbUser is not a valid user name."));
        }
        let seconds: i64 = match text(body, "DurationSeconds") {
            "" => 900,
            n => n
                .parse()
                .ok()
                .filter(|n| (900..=3600).contains(n))
                .ok_or_else(|| invalid("DurationSeconds must be between 900 and 3600."))?,
        };
        let prefix = if text(body, "AutoCreate") == "true" {
            "IAMA"
        } else {
            "IAM"
        };
        let expires = self.host.clock.now() + time::Duration::seconds(seconds);
        Ok(json!({
            "DbUser": format!("{prefix}:{}", user.to_ascii_lowercase()),
            "DbPassword": self.host.ids.hex(32),
            "Expiration": Self::stamp(expires),
        }))
    }

    fn default_parameters(&self, body: &Value) -> Result<Value, CloudError> {
        let family = required(body, "ParameterGroupFamily")?;
        if !FAMILIES.contains(&family) {
            return Err(invalid(format!("Unknown parameter group family {family}.")));
        }
        let all = self.parameters(&Value::Object(Map::new()), "");
        debug_assert_eq!(all.len(), DEFAULTS.len());
        let mut out = page(all, "Parameters", body)?;
        out["ParameterGroupFamily"] = json!(family);
        Ok(json!({ "DefaultClusterParameters": out }))
    }

    pub(crate) fn more(
        &self,
        ctx: &RequestContext,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateClusterSecurityGroup"
            | "DescribeClusterSecurityGroups"
            | "DeleteClusterSecurityGroup"
            | "AuthorizeClusterSecurityGroupIngress"
            | "RevokeClusterSecurityGroupIngress" => self.security_groups(ctx, op, body),
            "CreateSnapshotCopyGrant"
            | "DescribeSnapshotCopyGrants"
            | "DeleteSnapshotCopyGrant" => self.copy_grants(ctx, op, body),
            "EnableSnapshotCopy" | "DisableSnapshotCopy" | "ModifySnapshotCopyRetentionPeriod" => {
                self.snapshot_copy(ctx, op, body)
            }
            "EnableLogging" | "DisableLogging" | "DescribeLoggingStatus" => {
                self.logging(ctx, op, body)
            }
            "GetClusterCredentials" => self.credentials(ctx, body),
            "DescribeDefaultClusterParameters" => self.default_parameters(body),
            other => Err(CloudError::not_implemented("redshift", other)),
        }
    }

    /// `arn` of a record of `kind`, for the lists that name resources.
    pub(crate) fn record_arn(ctx: &RequestContext, kind: &str, record: &Value) -> String {
        let id = match kind {
            SECURITY => text(record, "ClusterSecurityGroupName").to_string(),
            GRANT => text(record, "SnapshotCopyGrantName").to_string(),
            CLUSTER => text(record, "ClusterIdentifier").to_string(),
            crate::SUBNETS => text(record, "ClusterSubnetGroupName").to_string(),
            crate::PARAMETERS => text(record, "ParameterGroupName").to_string(),
            _ => format!(
                "{}/{}",
                text(record, "ClusterIdentifier"),
                text(record, "SnapshotIdentifier")
            ),
        };
        arn(ctx, kind, &id)
    }
}
