//! Option groups, cluster endpoints, shard groups, roles, certificates and the Data API switch.

use crate::extras::page;
use crate::*;

pub(crate) const OPTION_GROUP: Kind = Kind {
    ty: "db-option-group",
    id_field: "OptionGroupName",
    arn_field: "OptionGroupArn",
    arn_segment: "og",
    not_found: "OptionGroupNotFoundFault",
    exists: "OptionGroupAlreadyExistsFault",
};
pub(crate) const CLUSTER_ENDPOINT: Kind = Kind {
    ty: "db-cluster-endpoint",
    id_field: "DBClusterEndpointIdentifier",
    arn_field: "DBClusterEndpointArn",
    arn_segment: "cluster-endpoint",
    not_found: "DBClusterEndpointNotFoundFault",
    exists: "DBClusterEndpointAlreadyExistsFault",
};
pub(crate) const SHARD_GROUP: Kind = Kind {
    ty: "db-shard-group",
    id_field: "DBShardGroupIdentifier",
    arn_field: "DBShardGroupArn",
    arn_segment: "shard-group",
    not_found: "DBShardGroupNotFound",
    exists: "DBShardGroupAlreadyExists",
};

const CERT_OVERRIDE: &str = "db-certificate-override";
const DEFAULT_CA: &str = "rds-ca-rsa2048-g1";
/// Identifier, start and end of the certificate authorities that new instances can use.
const CERTIFICATES: &[(&str, &str, &str)] = &[
    (
        "rds-ca-rsa2048-g1",
        "2021-05-19T00:00:00Z",
        "2061-05-19T00:00:00Z",
    ),
    (
        "rds-ca-rsa4096-g1",
        "2021-05-19T00:00:00Z",
        "2121-05-19T00:00:00Z",
    ),
    (
        "rds-ca-ecc384-g1",
        "2021-05-19T00:00:00Z",
        "2121-05-19T00:00:00Z",
    ),
];

/// The options an option group can hold, per engine family: name, description, port,
/// whether it is permanent and whether it is persistent.
fn options_of(engine: &str) -> &'static [(&'static str, &'static str, Option<i64>, bool, bool)] {
    match engine {
        "mysql" => &[
            (
                "MARIADB_AUDIT_PLUGIN",
                "MariaDB Audit Plugin",
                None,
                false,
                false,
            ),
            ("MEMCACHED", "Innodb Memcached", Some(11211), false, false),
        ],
        "mariadb" => &[(
            "MARIADB_AUDIT_PLUGIN",
            "MariaDB Audit Plugin",
            None,
            false,
            false,
        )],
        e if e.starts_with("sqlserver") => &[
            (
                "SQLSERVER_BACKUP_RESTORE",
                "Native backup and restore",
                None,
                false,
                false,
            ),
            ("TDE", "Transparent Data Encryption", None, true, true),
            (
                "SSRS",
                "SQL Server Reporting Services",
                Some(8443),
                false,
                false,
            ),
            (
                "SSAS",
                "SQL Server Analysis Services",
                Some(2383),
                false,
                false,
            ),
        ],
        e if e.starts_with("oracle") => &[
            (
                "S3_INTEGRATION",
                "Amazon S3 integration",
                None,
                false,
                false,
            ),
            ("STATSPACK", "Oracle Statspack", None, false, true),
            ("Timezone", "Time zone", None, false, true),
            (
                "NATIVE_NETWORK_ENCRYPTION",
                "Native network encryption",
                None,
                false,
                false,
            ),
            (
                "OEM",
                "Oracle Enterprise Manager Database Express",
                Some(1158),
                false,
                false,
            ),
        ],
        _ => &[],
    }
}

fn major_of(engine: &str, version: &str) -> String {
    let n = if engine == "mysql" || engine == "mariadb" {
        2
    } else {
        1
    };
    let major = version.split('.').take(n).collect::<Vec<_>>().join(".");
    if engine.starts_with("sqlserver") {
        format!("{major}.00")
    } else {
        major
    }
}

pub(crate) fn default_option_group(engine: &str, version: &str) -> String {
    format!(
        "default:{engine}-{}",
        major_of(engine, version).replace('.', "-")
    )
}

impl Rds {
    /// The option group an instance of `engine` may be given.
    pub(crate) fn option_group_for(
        &self,
        ctx: &RequestContext,
        name: &str,
        engine: &str,
        version: &str,
    ) -> Result<String, CloudError> {
        let lower = name.to_ascii_lowercase();
        if lower == default_option_group(engine, version) {
            return Ok(lower);
        }
        let group = self.find(ctx, OPTION_GROUP, name)?.body;
        if group["EngineName"] != engine
            || group["MajorEngineVersion"] != major_of(engine, version).as_str()
        {
            return Err(combination(format!(
                "The option group {name} is not for {engine} {}.",
                major_of(engine, version)
            )));
        }
        Ok(lower)
    }

    fn default_group_view(ctx: &RequestContext, name: &str) -> Option<Value> {
        let rest = name.strip_prefix("default:")?;
        let engine = [
            "mysql",
            "mariadb",
            "postgres",
            "sqlserver-ex",
            "sqlserver-se",
            "sqlserver-ee",
            "sqlserver-web",
            "oracle-ee",
            "oracle-se2",
        ]
        .into_iter()
        .find(|e| rest.starts_with(&format!("{e}-")))?;
        let major = rest[engine.len() + 1..].replace('-', ".");
        Some(json!({
            "OptionGroupName": name, "OptionGroupDescription": format!("Default option group for {engine} {major}"),
            "EngineName": engine, "MajorEngineVersion": major, "Options": [],
            "AllowsVpcAndNonVpcInstanceMemberships": true,
            "OptionGroupArn": Self::arn(ctx, OPTION_GROUP, name),
        }))
    }

    pub(crate) fn option_groups(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "OptionGroupName");
        match op {
            "CreateOptionGroup" => {
                let engine = str_of(b, "EngineName");
                if engine.starts_with("aurora") {
                    return Err(invalid("Aurora engines do not use option groups."));
                }
                if name.to_ascii_lowercase().starts_with("default:") {
                    return Err(invalid("Option group names cannot start with default:."));
                }
                let body = json!({
                    "OptionGroupDescription": b["OptionGroupDescription"],
                    "EngineName": engine,
                    "MajorEngineVersion": b["MajorEngineVersion"],
                    "Options": [],
                    "AllowsVpcAndNonVpcInstanceMemberships": true,
                });
                let g = self.insert(ctx, OPTION_GROUP, name, body, b)?;
                Ok(json!({ "OptionGroup": g }))
            }
            "CopyOptionGroup" => {
                let from = str_of(b, "SourceOptionGroupIdentifier");
                let from = from.split(":og:").last().unwrap_or(from);
                let lower = from.to_ascii_lowercase();
                let mut body = match self.get(ctx, OPTION_GROUP, from) {
                    Some(r) => r.body,
                    None => Self::default_group_view(ctx, &lower)
                        .ok_or_else(|| self.missing(ctx, OPTION_GROUP, from))?,
                };
                body["OptionGroupDescription"] = b["TargetOptionGroupDescription"].clone();
                let target = str_of(b, "TargetOptionGroupIdentifier");
                Ok(json!({ "OptionGroup": self.insert(ctx, OPTION_GROUP, target, body, b)? }))
            }
            "ModifyOptionGroup" => {
                let rec = self.find(ctx, OPTION_GROUP, name)?;
                let mut body = rec.body.clone();
                let engine = str_of(&body, "EngineName").to_string();
                let include = items(b.get("OptionsToInclude"));
                let remove = strings(b.get("OptionsToRemove"));
                if include.is_empty() && remove.is_empty() {
                    return Err(invalid(
                        "At least one option must be added, modified or removed.",
                    ));
                }
                let mut options = items(body.get("Options"));
                for n in &remove {
                    let at = options.iter().position(|o| o["OptionName"] == n.as_str());
                    let Some(at) = at else {
                        return Err(invalid(format!("Option {n} is not in the option group.")));
                    };
                    if options[at]["Permanent"] == true {
                        return Err(combination(format!(
                            "The option {n} is permanent and cannot be removed."
                        )));
                    }
                    options.remove(at);
                }
                for want in include {
                    let n = str_of(&want, "OptionName");
                    let Some(&(_, description, port, permanent, persistent)) =
                        options_of(&engine).iter().find(|o| o.0 == n)
                    else {
                        return Err(invalid(format!(
                            "The option {n} is not one MCLE knows for {engine}."
                        )));
                    };
                    let mut option = json!({
                        "OptionName": n, "OptionDescription": description,
                        "Permanent": permanent, "Persistent": persistent,
                        "OptionSettings": items(want.get("OptionSettings")),
                        "VpcSecurityGroupMemberships": strings(want.get("VpcSecurityGroupMemberships"))
                            .iter()
                            .map(|g| json!({"VpcSecurityGroupId": g, "Status": "active"}))
                            .collect::<Vec<_>>(),
                        "DBSecurityGroupMemberships": [],
                    });
                    if let Some(p) = int_of(&want, "Port").or(port) {
                        option["Port"] = json!(p);
                    }
                    copy(&mut option, &want, &["OptionVersion"]);
                    options.retain(|o| o["OptionName"] != n);
                    options.push(option);
                }
                body["Options"] = json!(options);
                Ok(json!({ "OptionGroup": self.update(ctx, rec, body)? }))
            }
            "DeleteOptionGroup" => {
                let lower = name.to_ascii_lowercase();
                let used = self.all(ctx, INSTANCE).iter().any(|i| {
                    i.body["OptionGroupMemberships"][0]["OptionGroupName"] == lower.as_str()
                }) || self
                    .all(ctx, SNAPSHOT)
                    .iter()
                    .any(|s| s.body["OptionGroupName"] == lower.as_str());
                self.find(ctx, OPTION_GROUP, name)?;
                if used {
                    return Err(fault(
                        "InvalidOptionGroupStateFault",
                        400,
                        format!("The option group {name} is in use."),
                    ));
                }
                self.remove(ctx, OPTION_GROUP, name)?;
                Ok(json!({}))
            }
            _ => {
                let list = match opt_str(b, "OptionGroupName") {
                    Some(n) => {
                        let lower = n.to_ascii_lowercase();
                        match self.get(ctx, OPTION_GROUP, n) {
                            Some(r) => vec![public(r.body)],
                            None => vec![Self::default_group_view(ctx, &lower)
                                .ok_or_else(|| self.missing(ctx, OPTION_GROUP, n))?],
                        }
                    }
                    None => self.describe(ctx, OPTION_GROUP, None, |g| {
                        opt_str(b, "EngineName").is_none_or(|e| g["EngineName"] == e)
                            && opt_str(b, "MajorEngineVersion")
                                .is_none_or(|v| g["MajorEngineVersion"] == v)
                    })?,
                };
                page(list, "OptionGroupsList", b, 100)
            }
        }
    }

    pub(crate) fn option_group_options(&self, b: &Value) -> Result<Value, CloudError> {
        let engine = opt_str(b, "EngineName")
            .ok_or_else(|| fault("MissingParameter", 400, "EngineName is required."))?;
        let major = str_of(b, "MajorEngineVersion");
        let list = options_of(engine)
            .iter()
            .map(|&(name, description, port, permanent, persistent)| {
                let mut o = json!({
                    "Name": name, "Description": description, "EngineName": engine,
                    "MajorEngineVersion": major, "PortRequired": port.is_some(),
                    "Permanent": permanent, "Persistent": persistent, "VpcOnly": false,
                    "RequiresAutoMinorEngineVersionUpgrade": false, "OptionsDependedOn": [],
                });
                if let Some(p) = port {
                    o["DefaultPort"] = json!(p);
                }
                o
            })
            .collect();
        page(list, "OptionGroupOptions", b, 100)
    }

    pub(crate) fn missing(&self, ctx: &RequestContext, kind: Kind, name: &str) -> CloudError {
        self.find(ctx, kind, name)
            .err()
            .unwrap_or_else(|| invalid(name))
    }

    fn members_of(
        &self,
        cluster: &Value,
        static_members: &[String],
        excluded: &[String],
    ) -> Result<(), CloudError> {
        if !static_members.is_empty() && !excluded.is_empty() {
            return Err(combination(
                "StaticMembers and ExcludedMembers cannot be used together.",
            ));
        }
        for m in static_members.iter().chain(excluded) {
            let lower = m.to_ascii_lowercase();
            if !items(cluster.get("DBClusterMembers"))
                .iter()
                .any(|x| x["DBInstanceIdentifier"] == lower.as_str())
            {
                return Err(fault(
                    "DBInstanceNotFound",
                    404,
                    format!("DB instance {m} is not a member of the cluster."),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn cluster_endpoints(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "DBClusterEndpointIdentifier");
        let lowered = |k: &str| -> Vec<String> {
            strings(b.get(k))
                .iter()
                .map(|s| s.to_ascii_lowercase())
                .collect()
        };
        let kind_of = |t: &str| match t {
            "READER" | "ANY" => Ok(t.to_string()),
            _ => Err(invalid("EndpointType must be READER or ANY.")),
        };
        match op {
            "CreateDBClusterEndpoint" => {
                let cluster = self
                    .find(ctx, CLUSTER, str_of(b, "DBClusterIdentifier"))?
                    .body;
                let neptune = cluster["Engine"] == "neptune";
                if !neptune && !str_of(&cluster, "Engine").starts_with("aurora") {
                    return Err(fault(
                        "InvalidDBClusterStateFault",
                        400,
                        "Custom endpoints are only for Aurora and Neptune clusters.",
                    ));
                }
                let custom = match str_of(b, "EndpointType") {
                    "WRITER" if neptune => "WRITER".to_string(),
                    other => kind_of(other)?,
                };
                let (statics, excluded) = (lowered("StaticMembers"), lowered("ExcludedMembers"));
                self.members_of(&cluster, &statics, &excluded)?;
                let (_, region) = account_region(ctx);
                let address = format!(
                    "{}.cluster-custom-{}.{region}.rds.amazonaws.com",
                    id.to_ascii_lowercase(),
                    self.suffix()
                );
                let body = json!({
                    "DBClusterIdentifier": cluster["DBClusterIdentifier"],
                    "DBClusterEndpointResourceIdentifier": format!("cluster-endpoint-{}", self.host.ids.alnum(26).to_ascii_uppercase()),
                    "Endpoint": address, "Status": "available", "EndpointType": "CUSTOM",
                    "CustomEndpointType": custom, "StaticMembers": statics, "ExcludedMembers": excluded,
                });
                self.insert(ctx, CLUSTER_ENDPOINT, id, body, b)
                    .map(untagged)
            }
            "ModifyDBClusterEndpoint" => {
                let rec = self.find(ctx, CLUSTER_ENDPOINT, id)?;
                let mut body = rec.body.clone();
                let cluster = self
                    .find(ctx, CLUSTER, str_of(&body, "DBClusterIdentifier"))?
                    .body;
                if let Some(t) = opt_str(b, "EndpointType") {
                    body["CustomEndpointType"] = json!(kind_of(t)?);
                }
                let (statics, excluded) = (lowered("StaticMembers"), lowered("ExcludedMembers"));
                if b.get("StaticMembers").is_some() || b.get("ExcludedMembers").is_some() {
                    self.members_of(&cluster, &statics, &excluded)?;
                    body["StaticMembers"] = json!(statics);
                    body["ExcludedMembers"] = json!(excluded);
                }
                self.update(ctx, rec, body).map(untagged)
            }
            "DeleteDBClusterEndpoint" => {
                let mut body = self.remove(ctx, CLUSTER_ENDPOINT, id)?;
                body["Status"] = json!("deleting");
                Ok(untagged(public(body)))
            }
            _ => {
                let cluster = opt_str(b, "DBClusterIdentifier");
                let wanted = opt_str(b, "DBClusterEndpointIdentifier").map(str::to_ascii_lowercase);
                let clusters = match cluster {
                    Some(c) => vec![self.find(ctx, CLUSTER, c)?.body],
                    None => self.all(ctx, CLUSTER).into_iter().map(|r| r.body).collect(),
                };
                // The writer and reader endpoints every cluster has come first.
                let mut list = Vec::new();
                for c in &clusters {
                    for (field, ty) in [("Endpoint", "WRITER"), ("ReaderEndpoint", "READER")] {
                        list.push(json!({
                            "DBClusterIdentifier": c["DBClusterIdentifier"],
                            "Endpoint": c[field], "Status": "available", "EndpointType": ty,
                        }));
                    }
                }
                list.extend(
                    self.all(ctx, CLUSTER_ENDPOINT)
                        .into_iter()
                        .map(|r| untagged(public(r.body)))
                        .filter(|e| {
                            clusters
                                .iter()
                                .any(|c| c["DBClusterIdentifier"] == e["DBClusterIdentifier"])
                        }),
                );
                for f in items(b.get("Filters")) {
                    let field = match str_of(&f, "Name") {
                        "db-cluster-endpoint-type" => "EndpointType",
                        "db-cluster-endpoint-custom-type" => "CustomEndpointType",
                        "db-cluster-endpoint-id" => "DBClusterEndpointIdentifier",
                        "db-cluster-endpoint-status" => "Status",
                        other => return Err(invalid(format!("Unrecognized filter: {other}"))),
                    };
                    let values = strings(f.get("Values"));
                    list.retain(|e| {
                        values
                            .iter()
                            .any(|v| str_of(e, field).eq_ignore_ascii_case(v))
                    });
                }
                if let Some(w) = wanted {
                    list.retain(|e| e["DBClusterEndpointIdentifier"] == w.as_str());
                }
                page(list, "DBClusterEndpoints", b, 100)
            }
        }
    }

    pub(crate) fn shard_groups(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "DBShardGroupIdentifier");
        let capacity = |k: &str| -> Result<Option<f64>, CloudError> {
            match b.get(k) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    .filter(|n| *n > 0.0)
                    .map(Some)
                    .ok_or_else(|| invalid(format!("{k} must be a positive number."))),
            }
        };
        let check = |body: &Value| -> Result<(), CloudError> {
            if body["MinACU"].as_f64() > body["MaxACU"].as_f64() {
                return Err(invalid("MinACU cannot be greater than MaxACU."));
            }
            match body["ComputeRedundancy"].as_i64() {
                Some(0..=2) => Ok(()),
                _ => Err(invalid("ComputeRedundancy must be 0, 1 or 2.")),
            }
        };
        match op {
            "CreateDBShardGroup" => {
                let cluster = self
                    .find(ctx, CLUSTER, str_of(b, "DBClusterIdentifier"))?
                    .body;
                if cluster["Engine"] != "aurora-postgresql" {
                    return Err(fault(
                        "UnsupportedDBEngineVersion",
                        400,
                        "DB shard groups need an Aurora PostgreSQL cluster.",
                    ));
                }
                if self
                    .all(ctx, SHARD_GROUP)
                    .iter()
                    .any(|g| g.body["DBClusterIdentifier"] == cluster["DBClusterIdentifier"])
                {
                    return Err(fault(
                        "MaxDBShardGroupLimitReached",
                        400,
                        "The cluster already has a DB shard group.",
                    ));
                }
                let max = capacity("MaxACU")?.ok_or_else(|| invalid("MaxACU is required."))?;
                let (_, region) = account_region(ctx);
                let lower = id.to_ascii_lowercase();
                let body = json!({
                    "DBShardGroupResourceId": format!("shardgroup-{}", self.host.ids.alnum(26).to_ascii_uppercase()),
                    "DBClusterIdentifier": cluster["DBClusterIdentifier"],
                    "MaxACU": max, "MinACU": capacity("MinACU")?.unwrap_or(max.min(16.0)),
                    "ComputeRedundancy": int_of(b, "ComputeRedundancy").unwrap_or(0),
                    "Status": "available",
                    "PubliclyAccessible": bool_of(b, "PubliclyAccessible").unwrap_or(false),
                    "Endpoint": format!("{lower}.shardgrp-{}.{region}.rds.amazonaws.com", self.suffix()),
                });
                check(&body)?;
                self.insert(ctx, SHARD_GROUP, id, body, b)
            }
            "ModifyDBShardGroup" => {
                let rec = self.find(ctx, SHARD_GROUP, id)?;
                let mut body = rec.body.clone();
                for k in ["MaxACU", "MinACU"] {
                    if let Some(v) = capacity(k)? {
                        body[k] = json!(v);
                    }
                }
                if let Some(n) = int_of(b, "ComputeRedundancy") {
                    body["ComputeRedundancy"] = json!(n);
                }
                check(&body)?;
                self.update(ctx, rec, body)
            }
            "RebootDBShardGroup" => Ok(public(self.find(ctx, SHARD_GROUP, id)?.body)),
            "DeleteDBShardGroup" => {
                let mut body = public(self.remove(ctx, SHARD_GROUP, id)?);
                body["Status"] = json!("deleting");
                Ok(body)
            }
            _ => {
                let list = self.describe(
                    ctx,
                    SHARD_GROUP,
                    opt_str(b, "DBShardGroupIdentifier"),
                    |_| true,
                )?;
                page(list, "DBShardGroups", b, 100)
            }
        }
    }

    pub(crate) fn roles(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let cluster = op.contains("DBCluster");
        let (kind, stem) = if cluster {
            (CLUSTER, "DBClusterRole")
        } else {
            (INSTANCE, "DBInstanceRole")
        };
        let rec = self.find(ctx, kind, str_of(b, kind.id_field))?;
        let mut body = rec.body.clone();
        let arn = str_of(b, "RoleArn");
        let feature = str_of(b, "FeatureName");
        if !arn.starts_with("arn:") || !arn.contains(":role/") {
            return Err(invalid(format!("Invalid role ARN: {arn}")));
        }
        if !cluster && feature.is_empty() {
            return Err(invalid("FeatureName is required."));
        }
        let mut roles = items(body.get("AssociatedRoles"));
        let found = roles
            .iter()
            .position(|r| r["RoleArn"] == arn && str_of(r, "FeatureName") == feature);
        if op.starts_with("Add") {
            let clash = roles.iter().any(|r| {
                r["RoleArn"] == arn && str_of(r, "FeatureName") == feature
                    || !feature.is_empty() && r["FeatureName"] == feature
            });
            if clash {
                return Err(fault(
                    &format!("{stem}AlreadyExists"),
                    400,
                    "A role is already associated for this feature.",
                ));
            }
            if roles.len() >= 5 {
                return Err(fault(
                    &format!("{stem}QuotaExceeded"),
                    400,
                    "No more roles can be associated.",
                ));
            }
            let mut role = json!({"RoleArn": arn, "Status": "ACTIVE"});
            if !feature.is_empty() {
                role["FeatureName"] = json!(feature);
            }
            roles.push(role);
        } else {
            let Some(at) = found else {
                return Err(fault(
                    &format!("{stem}NotFound"),
                    404,
                    format!("The role {arn} is not associated with this resource."),
                ));
            };
            roles.remove(at);
        }
        body["AssociatedRoles"] = json!(roles);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    /// The certificate authority a new instance gets unless it names one.
    pub(crate) fn default_ca(&self, ctx: &RequestContext) -> String {
        self.engine
            .get(&ctx.sandbox, CERT_OVERRIDE, &parent(ctx))
            .map(|r| str_of(&r.body, "CertificateIdentifier").to_string())
            .unwrap_or_else(|| DEFAULT_CA.to_string())
    }

    fn certificate(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let (_, region) = account_region(ctx);
        let Some((id, from, till)) = CERTIFICATES.iter().find(|c| c.0.eq_ignore_ascii_case(id))
        else {
            return Err(fault(
                "CertificateNotFound",
                404,
                format!("Certificate {id} not found."),
            ));
        };
        let mut out = json!({
            "CertificateIdentifier": id, "CertificateType": "CA", "ValidFrom": from, "ValidTill": till,
            "CertificateArn": format!("arn:aws:rds:{region}::cert:{id}"),
            "CustomerOverride": false,
        });
        if self.default_ca(ctx) == *id && *id != DEFAULT_CA {
            out["CustomerOverride"] = json!(true);
            out["CustomerOverrideValidTill"] = json!(till);
        }
        Ok(out)
    }

    pub(crate) fn certificates(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if op == "DescribeCertificates" {
            let list = match opt_str(b, "CertificateIdentifier") {
                Some(id) => vec![self.certificate(ctx, id)?],
                None => CERTIFICATES
                    .iter()
                    .map(|c| self.certificate(ctx, c.0))
                    .collect::<Result<_, _>>()?,
            };
            let mut out = page(list, "Certificates", b, 100)?;
            out["DefaultCertificateForNewLaunches"] = json!(self.default_ca(ctx));
            return Ok(out);
        }
        let remove = bool_of(b, "RemoveCustomerOverride") == Some(true);
        let chosen = opt_str(b, "CertificateIdentifier");
        let existing = self.engine.get(&ctx.sandbox, CERT_OVERRIDE, &parent(ctx));
        match (chosen, remove) {
            (Some(_), true) | (None, false) => {
                return Err(combination(
                    "Specify one of CertificateIdentifier and RemoveCustomerOverride.",
                ))
            }
            (Some(id), false) => {
                let cert = self.certificate(ctx, id)?;
                let body = json!({ "CertificateIdentifier": cert["CertificateIdentifier"] });
                match existing {
                    Some(r) => {
                        self.engine.replace(&ctx.sandbox, r, body)?;
                    }
                    None => {
                        let target = mcle_sdk::crud::CrudTarget {
                            id: parent(ctx),
                            name: "override".into(),
                            parent: parent(ctx),
                        };
                        self.engine
                            .create(&ctx.sandbox, CERT_OVERRIDE, &target, body)?;
                    }
                }
            }
            (None, true) => {
                if let Some(r) = existing {
                    self.engine.delete(&ctx.sandbox, CERT_OVERRIDE, &r.id);
                }
            }
        }
        let now = self.default_ca(ctx);
        Ok(json!({ "Certificate": self.certificate(ctx, &now)? }))
    }

    pub(crate) fn http_endpoint(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let arn = str_of(b, "ResourceArn");
        let rec = self
            .all(ctx, CLUSTER)
            .into_iter()
            .find(|r| r.body["DBClusterArn"] == arn)
            .ok_or_else(|| {
                fault(
                    "ResourceNotFoundFault",
                    404,
                    format!("The resource {arn} was not found."),
                )
            })?;
        if !str_of(&rec.body, "Engine").starts_with("aurora") || rec.body["Status"] != "available" {
            return Err(fault(
                "InvalidResourceStateFault",
                400,
                "The Data API needs an available Aurora cluster.",
            ));
        }
        let on = op == "EnableHttpEndpoint";
        let mut body = rec.body.clone();
        body["HttpEndpointEnabled"] = json!(on);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({ "ResourceArn": arn, "HttpEndpointEnabled": on }))
    }

    pub(crate) fn capacity(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let rec = self.find(ctx, CLUSTER, str_of(b, "DBClusterIdentifier"))?;
        if rec.body["EngineMode"] != "serverless" {
            return Err(fault(
                "InvalidDBClusterStateFault",
                400,
                "Only an Aurora Serverless v1 cluster has a current capacity to change.",
            ));
        }
        let capacity = int_of(b, "Capacity").unwrap_or(0);
        if ![1, 2, 4, 8, 16, 32, 64, 128, 192, 256, 384].contains(&capacity) {
            return Err(fault(
                "InvalidDBClusterCapacityFault",
                400,
                format!("{capacity} is not a valid capacity."),
            ));
        }
        let action = opt_str(b, "TimeoutAction").unwrap_or("RollbackCapacityChange");
        if !matches!(
            action,
            "RollbackCapacityChange" | "ForceApplyCapacityChange"
        ) {
            return Err(invalid(format!("Invalid TimeoutAction: {action}")));
        }
        let mut body = rec.body.clone();
        let current = body["Capacity"].as_i64().unwrap_or(2);
        body["Capacity"] = json!(capacity);
        let id = body["DBClusterIdentifier"].clone();
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({
            "DBClusterIdentifier": id, "PendingCapacity": capacity, "CurrentCapacity": current,
            "SecondsBeforeTimeout": int_of(b, "SecondsBeforeTimeout").unwrap_or(300),
            "TimeoutAction": action,
        }))
    }
}

/// Drops the tag list from shapes that do not carry one.
pub(crate) fn untagged(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.remove("TagList");
    }
    v
}
