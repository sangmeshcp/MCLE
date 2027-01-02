#![forbid(unsafe_code)]
#![recursion_limit = "256"]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extras;
mod family;
mod global;
mod more;
mod proxy;

use global::SUBSCRIPTION;
use more::{CLUSTER_ENDPOINT, OPTION_GROUP, SHARD_GROUP};
use proxy::{PROXY, PROXY_ENDPOINT};

use mcle_cloud_aws::{query, xml};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const NS: &str = "http://rds.amazonaws.com/doc/2014-10-31/";
const EC2_SUBNET: &str = "subnet";
const HOSTED_ZONE: &str = "Z2R2ITUGPM61AM";

/// Subnet and parameter groups, DB instances, Aurora clusters and snapshots. Everything is
/// `available` as soon as it is created.
pub struct Rds {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Rds {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

#[derive(Clone, Copy, PartialEq)]
struct Kind {
    ty: &'static str,
    id_field: &'static str,
    arn_field: &'static str,
    arn_segment: &'static str,
    not_found: &'static str,
    exists: &'static str,
}

const SUBNET_GROUP: Kind = Kind {
    ty: "db-subnet-group",
    id_field: "DBSubnetGroupName",
    arn_field: "DBSubnetGroupArn",
    arn_segment: "subgrp",
    not_found: "DBSubnetGroupNotFoundFault",
    exists: "DBSubnetGroupAlreadyExists",
};
const PARAMETER_GROUP: Kind = Kind {
    ty: "db-parameter-group",
    id_field: "DBParameterGroupName",
    arn_field: "DBParameterGroupArn",
    arn_segment: "pg",
    not_found: "DBParameterGroupNotFound",
    exists: "DBParameterGroupAlreadyExists",
};
const CLUSTER_PARAMETER_GROUP: Kind = Kind {
    ty: "db-cluster-parameter-group",
    id_field: "DBClusterParameterGroupName",
    arn_field: "DBClusterParameterGroupArn",
    arn_segment: "cluster-pg",
    not_found: "DBParameterGroupNotFound",
    exists: "DBParameterGroupAlreadyExists",
};
const INSTANCE: Kind = Kind {
    ty: "db-instance",
    id_field: "DBInstanceIdentifier",
    arn_field: "DBInstanceArn",
    arn_segment: "db",
    not_found: "DBInstanceNotFound",
    exists: "DBInstanceAlreadyExists",
};
const CLUSTER: Kind = Kind {
    ty: "db-cluster",
    id_field: "DBClusterIdentifier",
    arn_field: "DBClusterArn",
    arn_segment: "cluster",
    not_found: "DBClusterNotFoundFault",
    exists: "DBClusterAlreadyExistsFault",
};
const SNAPSHOT: Kind = Kind {
    ty: "db-snapshot",
    id_field: "DBSnapshotIdentifier",
    arn_field: "DBSnapshotArn",
    arn_segment: "snapshot",
    not_found: "DBSnapshotNotFound",
    exists: "DBSnapshotAlreadyExists",
};
const CLUSTER_SNAPSHOT: Kind = Kind {
    ty: "db-cluster-snapshot",
    id_field: "DBClusterSnapshotIdentifier",
    arn_field: "DBClusterSnapshotArn",
    arn_segment: "cluster-snapshot",
    not_found: "DBClusterSnapshotNotFoundFault",
    exists: "DBClusterSnapshotAlreadyExistsFault",
};
const KINDS: [Kind; 13] = [
    SUBNET_GROUP,
    PARAMETER_GROUP,
    CLUSTER_PARAMETER_GROUP,
    INSTANCE,
    CLUSTER,
    SNAPSHOT,
    CLUSTER_SNAPSHOT,
    OPTION_GROUP,
    CLUSTER_ENDPOINT,
    SHARD_GROUP,
    PROXY,
    PROXY_ENDPOINT,
    SUBSCRIPTION,
];

fn fault(code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    let kind = match status {
        404 => ErrorKind::NotFound,
        _ if code.contains("AlreadyExists") => ErrorKind::AlreadyExists,
        _ if code.starts_with("Invalid") && code.contains("State") => ErrorKind::Conflict,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    fault("InvalidParameterValue", 400, msg)
}

fn combination(msg: impl Into<String>) -> CloudError {
    fault("InvalidParameterCombination", 400, msg)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn opt_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn int_of(v: &Value, k: &str) -> Option<i64> {
    match v.get(k)? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

fn bool_of(v: &Value, k: &str) -> Option<bool> {
    match v.get(k)? {
        Value::String(s) => Some(s == "true"),
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

/// A query list, whether decoded as an array or under its item element name.
fn items(v: Option<&Value>) -> Vec<Value> {
    match v {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Object(o)) if o.len() == 1 => match o.values().next() {
            Some(Value::Array(a)) => a.clone(),
            Some(other) => vec![other.clone()],
            None => vec![],
        },
        Some(Value::Null) | None => vec![],
        Some(other) => vec![other.clone()],
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    items(v)
        .iter()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn parent(ctx: &RequestContext) -> String {
    let (a, r) = account_region(ctx);
    format!("{a}/{r}")
}

fn copy(dst: &mut Value, src: &Value, keys: &[&str]) {
    for k in keys {
        if let Some(v) = src.get(*k).filter(|v| !v.is_null()) {
            dst[*k] = v.clone();
        }
    }
}

fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

/// An engine's server, default version, port, parameter group family and licence model.
struct EngineInfo {
    server: Option<Engine>,
    version: String,
    port: u16,
    family: String,
    license: &'static str,
}

fn engine_info(engine: &str, version: Option<&str>) -> EngineInfo {
    let major = |v: &str, n: usize| v.split('.').take(n).collect::<Vec<_>>().join(".");
    let (server, default, port, license) = match engine {
        "postgres" | "aurora-postgresql" => {
            (Some(Engine::Postgres), "16.4", 5432, "postgresql-license")
        }
        "mysql" => (
            Some(Engine::Mysql),
            "8.0.39",
            3306,
            "general-public-license",
        ),
        "mariadb" => (
            Some(Engine::Mysql),
            "10.11.9",
            3306,
            "general-public-license",
        ),
        "aurora-mysql" => (
            Some(Engine::Mysql),
            "8.0.mysql_aurora.3.07.1",
            3306,
            "general-public-license",
        ),
        e if e.starts_with("sqlserver") => (
            Some(Engine::SqlServer),
            "16.00.4135.4.v1",
            1433,
            "license-included",
        ),
        e if e.starts_with("oracle") => (
            None,
            "19.0.0.0.ru-2024-07.rur-2024-07.r1",
            1521,
            "bring-your-own-license",
        ),
        e if e.starts_with("db2") => (
            None,
            "11.5.9.0.sb00000000.r1",
            50000,
            "bring-your-own-license",
        ),
        "docdb" => (Some(Engine::Documentdb), "5.0.0", 27017, "na"),
        "neptune" => (Some(Engine::Arcadedb), "1.4.5.1", 8182, "amazon-license"),
        _ => (None, "1.0", 3306, "general-public-license"),
    };
    let version = version
        .filter(|v| !v.is_empty())
        .unwrap_or(default)
        .to_string();
    let family = match engine {
        "postgres" | "aurora-postgresql" => format!("{engine}{}", major(&version, 1)),
        "mysql" | "mariadb" | "aurora-mysql" | "docdb" | "neptune" => {
            format!("{engine}{}", major(&version, 2))
        }
        e if e.starts_with("sqlserver") => {
            format!("{e}-{}.0", major(&version, 1).trim_start_matches('0'))
        }
        e if e.starts_with("oracle") => format!("{e}-{}", major(&version, 1)),
        e => format!("{e}{}", major(&version, 1)),
    };
    EngineInfo {
        server,
        version,
        port,
        family,
        license,
    }
}

/// The version the sidecar image is chosen by.
fn server_version(engine: &str, version: &str) -> String {
    match engine {
        "mariadb" => "8.0".into(),
        "aurora-mysql" => version
            .split(".mysql_aurora")
            .next()
            .unwrap_or("8.0")
            .into(),
        _ => version.into(),
    }
}

impl Rds {
    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    fn arn(ctx: &RequestContext, kind: Kind, name: &str) -> String {
        let (account, region) = account_region(ctx);
        format!("arn:aws:rds:{region}:{account}:{}:{name}", kind.arn_segment)
    }

    fn key(ctx: &RequestContext, name: &str) -> String {
        format!("{}/{}", parent(ctx), name.to_ascii_lowercase())
    }

    fn suffix(&self) -> String {
        self.host.ids.alnum(12).to_ascii_lowercase()
    }

    fn get(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Option<CrudRecord> {
        self.engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, name))
    }

    fn find(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Result<CrudRecord, CloudError> {
        self.get(ctx, kind, name).ok_or_else(|| {
            let what = kind
                .id_field
                .trim_end_matches("Name")
                .trim_end_matches("Identifier");
            fault(kind.not_found, 404, format!("{what} {name} not found."))
        })
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        name: &str,
        mut body: Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if self.get(ctx, kind, name).is_some() {
            return Err(fault(
                kind.exists,
                400,
                format!("{} {name} already exists.", kind.id_field),
            ));
        }
        body[kind.id_field] = json!(name.to_ascii_lowercase());
        body[kind.arn_field] = json!(Self::arn(ctx, kind, &name.to_ascii_lowercase()));
        body["TagList"] = json!(items(b.get("Tags")));
        let t = CrudTarget {
            id: Self::key(ctx, name),
            name: name.to_ascii_lowercase(),
            parent: parent(ctx),
        };
        self.engine
            .create(&ctx.sandbox, kind.ty, &t, body.clone())?;
        Ok(public(body))
    }

    fn all(&self, ctx: &RequestContext, kind: Kind) -> Vec<CrudRecord> {
        let mut recs = self.engine.list(&ctx.sandbox, kind.ty, &parent(ctx));
        recs.sort_by_key(|r| r.created);
        recs
    }

    fn update(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        body: Value,
    ) -> Result<Value, CloudError> {
        Ok(public(self.engine.replace(&ctx.sandbox, rec, body)?.body))
    }

    fn remove(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Result<Value, CloudError> {
        let rec = self.find(ctx, kind, name)?;
        self.engine.delete(&ctx.sandbox, kind.ty, &rec.id);
        Ok(rec.body)
    }

    /// One named record, or every record matching `keep`.
    fn describe(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        name: Option<&str>,
        keep: impl Fn(&Value) -> bool,
    ) -> Result<Vec<Value>, CloudError> {
        Ok(match name.filter(|n| !n.is_empty()) {
            Some(n) => vec![public(self.find(ctx, kind, n)?.body)],
            None => self
                .all(ctx, kind)
                .into_iter()
                .map(|r| public(r.body))
                .filter(|v| keep(v))
                .collect(),
        })
    }

    fn subnets(&self, ctx: &RequestContext, ids: &[String]) -> (Value, Vec<Value>) {
        let (_, region) = account_region(ctx);
        let mut vpc = json!("vpc-default");
        let subnets = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let rec = self
                    .engine
                    .get(&ctx.sandbox, EC2_SUBNET, &format!("{}/{id}", parent(ctx)));
                let az = rec
                    .as_ref()
                    .map(|r| r.body["AvailabilityZone"].clone())
                    .unwrap_or(json!(format!("{region}{}", ["a", "b", "c"][i % 3])));
                if let Some(r) = &rec {
                    vpc = r.body["VpcId"].clone();
                }
                json!({"SubnetIdentifier": id, "SubnetAvailabilityZone": {"Name": az}, "SubnetOutpost": {}, "SubnetStatus": "Active"})
            })
            .collect();
        (vpc, subnets)
    }

    fn subnet_group(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "DBSubnetGroupName");
        match op {
            "CreateDBSubnetGroup" | "ModifyDBSubnetGroup" => {
                let ids = strings(b.get("SubnetIds"));
                if op == "CreateDBSubnetGroup" && ids.len() < 2 {
                    return Err(fault(
                        "DBSubnetGroupDoesNotCoverEnoughAZs",
                        400,
                        "The DB subnet group doesn't meet Availability Zone (AZ) coverage requirement. Current AZ coverage: 1. Add subnets to cover at least 2 AZs.",
                    ));
                }
                let (vpc, subnets) = self.subnets(ctx, &ids);
                if op == "ModifyDBSubnetGroup" {
                    let rec = self.find(ctx, SUBNET_GROUP, name)?;
                    let mut body = rec.body.clone();
                    copy(&mut body, b, &["DBSubnetGroupDescription"]);
                    if !ids.is_empty() {
                        body["VpcId"] = vpc;
                        body["Subnets"] = json!(subnets);
                    }
                    return Ok(json!({ "DBSubnetGroup": self.update(ctx, rec, body)? }));
                }
                let body = json!({
                    "DBSubnetGroupDescription": b["DBSubnetGroupDescription"],
                    "VpcId": vpc,
                    "SubnetGroupStatus": "Complete",
                    "Subnets": subnets,
                    "SupportedNetworkTypes": ["IPV4"],
                });
                let g = self.insert(ctx, SUBNET_GROUP, name, body, b)?;
                Ok(json!({ "DBSubnetGroup": g }))
            }
            "DeleteDBSubnetGroup" => {
                let lower = name.to_ascii_lowercase();
                let used = self
                    .all(ctx, INSTANCE)
                    .iter()
                    .any(|c| c.body["DBSubnetGroup"]["DBSubnetGroupName"] == lower.as_str())
                    || self
                        .all(ctx, CLUSTER)
                        .iter()
                        .any(|c| c.body["DBSubnetGroup"] == lower.as_str());
                if used {
                    return Err(fault(
                        "InvalidDBSubnetGroupStateFault",
                        400,
                        format!("Cannot delete the subnet group '{name}' because at least one database instance: is still using it."),
                    ));
                }
                self.remove(ctx, SUBNET_GROUP, name)?;
                Ok(json!({}))
            }
            _ => {
                let list = self.describe(ctx, SUBNET_GROUP, Some(name), |_| true)?;
                Ok(json!({ "DBSubnetGroups": list }))
            }
        }
    }

    /// DB and cluster parameter groups; `default.*` groups exist implicitly.
    fn parameter_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let kind = if op.contains("DBCluster") {
            CLUSTER_PARAMETER_GROUP
        } else {
            PARAMETER_GROUP
        };
        let name = str_of(b, kind.id_field);
        let plural = if kind == PARAMETER_GROUP {
            "DBParameterGroups"
        } else {
            "DBClusterParameterGroups"
        };
        let singular = plural.trim_end_matches('s');
        let default = |n: &str| {
            let family = n.trim_start_matches("default.");
            let mut v = json!({
                kind.id_field: n,
                "DBParameterGroupFamily": family,
                "Description": format!("Default parameter group for {family}"),
            });
            v[kind.arn_field] = json!(Self::arn(ctx, kind, n));
            v
        };
        match op {
            o if o.starts_with("Create") => {
                let body = json!({
                    "DBParameterGroupFamily": b["DBParameterGroupFamily"],
                    "Description": b["Description"],
                    "_parameters": {},
                });
                let g = self.insert(ctx, kind, name, body, b)?;
                Ok(json!({ singular: g }))
            }
            o if o.starts_with("Modify") || o.starts_with("Reset") => {
                if name.starts_with("default.") {
                    return Err(fault(
                        "InvalidDBParameterGroupState",
                        400,
                        "Default parameter groups cannot be modified.",
                    ));
                }
                let rec = self.find(ctx, kind, name)?;
                let mut body = rec.body.clone();
                let mut params = body["_parameters"].as_object().cloned().unwrap_or_default();
                let given = items(b.get("Parameters"));
                if o.starts_with("Reset")
                    && (bool_of(b, "ResetAllParameters") == Some(true) || given.is_empty())
                {
                    params.clear();
                }
                for p in given {
                    let k = str_of(&p, "ParameterName").to_string();
                    if o.starts_with("Modify") {
                        params.insert(
                            k,
                            json!({
                                "ParameterValue": p.get("ParameterValue").cloned().unwrap_or(json!("")),
                                "ApplyMethod": p.get("ApplyMethod").cloned().unwrap_or(json!("immediate")),
                            }),
                        );
                    } else {
                        params.remove(&k);
                    }
                }
                body["_parameters"] = Value::Object(params);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ kind.id_field: name.to_ascii_lowercase() }))
            }
            "DescribeDBParameters" | "DescribeDBClusterParameters" => {
                let params = match self.get(ctx, kind, name) {
                    Some(rec) => rec.body["_parameters"].clone(),
                    None if name.starts_with("default.") => json!({}),
                    None => {
                        return Err(self
                            .find(ctx, kind, name)
                            .err()
                            .unwrap_or_else(|| invalid(name)))
                    }
                };
                let source = str_of(b, "Source");
                if !matches!(source, "" | "user" | "system" | "engine-default") {
                    return Err(invalid(format!("Invalid parameter source: {source}")));
                }
                let list: Vec<Value> = params
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|_| source.is_empty() || source == "user")
                    .map(|(k, v)| {
                        json!({
                            "ParameterName": k, "ParameterValue": v["ParameterValue"], "ApplyMethod": v["ApplyMethod"],
                            "Source": "user", "ApplyType": "dynamic", "DataType": "string", "IsModifiable": true,
                        })
                    })
                    .collect();
                extras::page(list, "Parameters", b, 100)
            }
            o if o.starts_with("Delete") => {
                self.remove(ctx, kind, name)?;
                Ok(json!({}))
            }
            _ => {
                let list = match opt_str(b, kind.id_field) {
                    Some(n) if n.starts_with("default.") && self.get(ctx, kind, n).is_none() => {
                        vec![default(n)]
                    }
                    n => self.describe(ctx, kind, n, |_| true)?,
                };
                Ok(json!({ plural: list }))
            }
        }
    }

    fn subnet_group_summary(
        &self,
        ctx: &RequestContext,
        name: Option<&str>,
    ) -> Result<Value, CloudError> {
        match name {
            Some(n) => {
                let g = public(self.find(ctx, SUBNET_GROUP, n)?.body);
                Ok(json!({
                    "DBSubnetGroupName": g["DBSubnetGroupName"], "DBSubnetGroupDescription": g["DBSubnetGroupDescription"],
                    "VpcId": g["VpcId"], "SubnetGroupStatus": "Complete", "Subnets": g["Subnets"],
                    "SupportedNetworkTypes": ["IPV4"],
                }))
            }
            None => {
                let (vpc, subnets) =
                    self.subnets(ctx, &["subnet-default-a".into(), "subnet-default-b".into()]);
                Ok(json!({
                    "DBSubnetGroupName": "default", "DBSubnetGroupDescription": "default", "VpcId": vpc,
                    "SubnetGroupStatus": "Complete", "Subnets": subnets, "SupportedNetworkTypes": ["IPV4"],
                }))
            }
        }
    }

    fn security_groups(b: &Value) -> Vec<Value> {
        let ids = strings(b.get("VpcSecurityGroupIds"));
        let ids = if ids.is_empty() {
            vec!["sg-default".to_string()]
        } else {
            ids
        };
        ids.iter()
            .map(|s| json!({"VpcSecurityGroupId": s, "Status": "active"}))
            .collect()
    }

    fn instance_body(
        &self,
        ctx: &RequestContext,
        id: &str,
        b: &Value,
        cluster: Option<&Value>,
        local: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let (_, region) = account_region(ctx);
        let engine = opt_str(b, "Engine")
            .or_else(|| cluster.and_then(|c| opt_str(c, "Engine")))
            .ok_or_else(|| {
                fault(
                    "MissingParameter",
                    400,
                    "The request must contain the parameter Engine",
                )
            })?;
        let version = opt_str(b, "EngineVersion")
            .or_else(|| cluster.and_then(|c| opt_str(c, "EngineVersion")));
        let info = engine_info(engine, version);
        let port = local
            .and_then(|l| l["Port"].as_i64())
            .or_else(|| cluster.and_then(|c| int_of(c, "Port")))
            .or_else(|| int_of(b, "Port"))
            .unwrap_or(i64::from(info.port));
        let address = local
            .and_then(|l| l["Address"].as_str().map(str::to_string))
            .unwrap_or_else(|| {
                format!(
                    "{}.{}.{region}.rds.amazonaws.com",
                    id.to_ascii_lowercase(),
                    self.suffix()
                )
            });
        let az = opt_str(b, "AvailabilityZone")
            .map(str::to_string)
            .unwrap_or_else(|| format!("{region}a"));
        let pg = opt_str(b, "DBParameterGroupName")
            .map(str::to_string)
            .unwrap_or_else(|| format!("default.{}", info.family));
        let subnet_group = match cluster {
            Some(c) => self.subnet_group_summary(
                ctx,
                opt_str(c, "DBSubnetGroup").filter(|s| *s != "default"),
            )?,
            None => self.subnet_group_summary(ctx, opt_str(b, "DBSubnetGroupName"))?,
        };
        let aurora = engine.starts_with("aurora");
        let mut v = json!({
            "DBInstanceClass": b.get("DBInstanceClass").cloned().unwrap_or(json!("db.t3.micro")),
            "Engine": engine,
            "EngineVersion": info.version,
            "DBInstanceStatus": "available",
            "MasterUsername": cluster.map(|c| c["MasterUsername"].clone()).unwrap_or_else(|| b.get("MasterUsername").cloned().unwrap_or(Value::Null)),
            "Endpoint": {"Address": address, "Port": port, "HostedZoneId": HOSTED_ZONE},
            "AllocatedStorage": if aurora { 1 } else { int_of(b, "AllocatedStorage").unwrap_or(20) },
            "InstanceCreateTime": self.now(),
            "PreferredBackupWindow": b.get("PreferredBackupWindow").cloned().unwrap_or(json!("03:00-04:00")),
            "BackupRetentionPeriod": int_of(b, "BackupRetentionPeriod").unwrap_or(if aurora { 1 } else { 0 }),
            "DBSecurityGroups": [],
            "VpcSecurityGroups": Self::security_groups(b),
            "DBParameterGroups": [{"DBParameterGroupName": pg, "ParameterApplyStatus": "in-sync"}],
            "AvailabilityZone": az,
            "DBSubnetGroup": subnet_group,
            "PreferredMaintenanceWindow": b.get("PreferredMaintenanceWindow").cloned().unwrap_or(json!("sun:05:00-sun:06:00")),
            "PendingModifiedValues": {},
            "LatestRestorableTime": self.now(),
            "MultiAZ": bool_of(b, "MultiAZ").unwrap_or(false),
            "AutoMinorVersionUpgrade": bool_of(b, "AutoMinorVersionUpgrade").unwrap_or(true),
            "ReadReplicaDBInstanceIdentifiers": [],
            "LicenseModel": b.get("LicenseModel").cloned().unwrap_or(json!(info.license)),
            "OptionGroupMemberships": [{"OptionGroupName": more::default_option_group(engine, &info.version), "Status": "in-sync"}],
            "PubliclyAccessible": bool_of(b, "PubliclyAccessible").unwrap_or(false),
            "StorageType": b.get("StorageType").cloned().unwrap_or(json!(if aurora { "aurora" } else { "gp2" })),
            "DbInstancePort": 0,
            "StorageEncrypted": cluster.map(|c| c["StorageEncrypted"].clone()).unwrap_or_else(|| json!(bool_of(b, "StorageEncrypted").unwrap_or(false))),
            "DbiResourceId": format!("db-{}", self.host.ids.alnum(26).to_ascii_uppercase()),
            "CACertificateIdentifier": b.get("CACertificateIdentifier").cloned().unwrap_or_else(|| json!(self.default_ca(ctx))),
            "DomainMemberships": [],
            "CopyTagsToSnapshot": bool_of(b, "CopyTagsToSnapshot").unwrap_or(false),
            "MonitoringInterval": int_of(b, "MonitoringInterval").unwrap_or(0),
            "PromotionTier": int_of(b, "PromotionTier").unwrap_or(1),
            "IAMDatabaseAuthenticationEnabled": bool_of(b, "EnableIAMDatabaseAuthentication").unwrap_or(false),
            "PerformanceInsightsEnabled": bool_of(b, "EnablePerformanceInsights").unwrap_or(false),
            "DeletionProtection": bool_of(b, "DeletionProtection").unwrap_or(false),
            "AssociatedRoles": [],
            "CustomerOwnedIpEnabled": false,
            "BackupTarget": "region",
            "NetworkType": b.get("NetworkType").cloned().unwrap_or(json!("IPV4")),
            "EnabledCloudwatchLogsExports": strings(b.get("EnableCloudwatchLogsExports")),
            "CertificateDetails": {"CAIdentifier": "rds-ca-rsa2048-g1", "ValidTill": "2061-01-01T00:00:00Z"},
            "DedicatedLogVolume": false,
            "IsStorageConfigUpgradeAvailable": false,
            "EngineLifecycleSupport": "open-source-rds-extended-support",
        });
        if let Some(c) = cluster {
            v["DBClusterIdentifier"] = c["DBClusterIdentifier"].clone();
            v["DatabaseName"] = c.get("DatabaseName").cloned().unwrap_or(Value::Null);
        }
        if let Some(n) = opt_str(b, "DBName") {
            v["DBName"] = json!(n);
        }
        copy(
            &mut v,
            b,
            &[
                "KmsKeyId",
                "Iops",
                "StorageThroughput",
                "MaxAllocatedStorage",
                "MonitoringRoleArn",
                "Timezone",
            ],
        );
        if let Some(n) = int_of(b, "Iops") {
            v["Iops"] = json!(n);
        }
        if let Some(n) = int_of(b, "MaxAllocatedStorage") {
            v["MaxAllocatedStorage"] = json!(n);
        }
        if let Some(n) = int_of(b, "StorageThroughput") {
            v["StorageThroughput"] = json!(n);
        }
        if let Some(l) = local {
            v["_local"] = l.clone();
        }
        family::shape_instance(engine, &mut v);
        Ok(v)
    }

    /// Sets the option group the request names; without one the engine's default stays.
    fn apply_option_group(
        &self,
        ctx: &RequestContext,
        body: &mut Value,
        b: &Value,
    ) -> Result<(), CloudError> {
        if let Some(name) = opt_str(b, "OptionGroupName") {
            let group = self.option_group_for(
                ctx,
                name,
                str_of(body, "Engine"),
                str_of(body, "EngineVersion"),
            )?;
            body["OptionGroupMemberships"] =
                json!([{"OptionGroupName": group, "Status": "in-sync"}]);
        }
        Ok(())
    }

    fn set_members(
        &self,
        ctx: &RequestContext,
        cluster: &str,
        add: Option<&str>,
        drop: Option<&str>,
    ) -> Result<(), CloudError> {
        let Some(rec) = self.get(ctx, CLUSTER, cluster) else {
            return Ok(());
        };
        let mut body = rec.body.clone();
        let mut members = items(body.get("DBClusterMembers"));
        if let Some(d) = drop {
            members.retain(|m| m["DBInstanceIdentifier"] != d);
        }
        if let Some(a) = add {
            members.push(json!({"DBInstanceIdentifier": a, "IsClusterWriter": false, "DBClusterParameterGroupStatus": "in-sync", "PromotionTier": 1}));
        }
        if !members.iter().any(|m| m["IsClusterWriter"] == true) {
            if let Some(first) = members.first_mut() {
                first["IsClusterWriter"] = json!(true);
            }
        }
        body["DBClusterMembers"] = json!(members);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    fn set_replicas(
        &self,
        ctx: &RequestContext,
        source: &str,
        add: Option<&str>,
        drop: Option<&str>,
    ) -> Result<(), CloudError> {
        let Some(rec) = self.get(ctx, INSTANCE, source) else {
            return Ok(());
        };
        let mut body = rec.body.clone();
        let mut ids = strings(body.get("ReadReplicaDBInstanceIdentifiers"));
        ids.retain(|i| Some(i.as_str()) != drop);
        if let Some(a) = add {
            ids.push(a.into());
        }
        body["ReadReplicaDBInstanceIdentifiers"] = json!(ids);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(())
    }

    fn modify_instance(body: &mut Value, b: &Value) {
        copy(
            body,
            b,
            &[
                "DBInstanceClass",
                "EngineVersion",
                "PreferredBackupWindow",
                "PreferredMaintenanceWindow",
                "StorageType",
                "CACertificateIdentifier",
                "MonitoringRoleArn",
                "NetworkType",
            ],
        );
        for k in [
            "AllocatedStorage",
            "BackupRetentionPeriod",
            "Iops",
            "MaxAllocatedStorage",
            "StorageThroughput",
            "MonitoringInterval",
            "PromotionTier",
        ] {
            if let Some(n) = int_of(b, k) {
                body[k] = json!(n);
            }
        }
        for (k, field) in [
            ("MultiAZ", "MultiAZ"),
            ("AutoMinorVersionUpgrade", "AutoMinorVersionUpgrade"),
            ("PubliclyAccessible", "PubliclyAccessible"),
            ("DeletionProtection", "DeletionProtection"),
            ("CopyTagsToSnapshot", "CopyTagsToSnapshot"),
            (
                "EnableIAMDatabaseAuthentication",
                "IAMDatabaseAuthenticationEnabled",
            ),
            ("EnablePerformanceInsights", "PerformanceInsightsEnabled"),
        ] {
            if let Some(v) = bool_of(b, k) {
                body[field] = json!(v);
            }
        }
        if let Some(pg) = opt_str(b, "DBParameterGroupName") {
            body["DBParameterGroups"] =
                json!([{"DBParameterGroupName": pg, "ParameterApplyStatus": "in-sync"}]);
        }
        if !strings(b.get("VpcSecurityGroupIds")).is_empty() {
            body["VpcSecurityGroups"] = json!(Self::security_groups(b));
        }
        if let Some(c) = b.get("CloudwatchLogsExportConfiguration") {
            let mut logs = strings(body.get("EnabledCloudwatchLogsExports"));
            let disable = strings(c.get("DisableLogTypes"));
            logs.retain(|l| !disable.contains(l));
            for l in strings(c.get("EnableLogTypes")) {
                if !logs.contains(&l) {
                    logs.push(l);
                }
            }
            body["EnabledCloudwatchLogsExports"] = json!(logs);
        }
    }

    fn snapshot_of(
        &self,
        ctx: &RequestContext,
        snap: &str,
        inst: &Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let body = json!({
            "DBInstanceIdentifier": inst["DBInstanceIdentifier"],
            "SnapshotCreateTime": self.now(),
            "Engine": inst["Engine"],
            "AllocatedStorage": inst["AllocatedStorage"],
            "Status": "available",
            "Port": inst["Endpoint"]["Port"],
            "AvailabilityZone": inst["AvailabilityZone"],
            "VpcId": inst["DBSubnetGroup"]["VpcId"],
            "InstanceCreateTime": inst["InstanceCreateTime"],
            "MasterUsername": inst["MasterUsername"],
            "EngineVersion": inst["EngineVersion"],
            "LicenseModel": inst["LicenseModel"],
            "SnapshotType": "manual",
            "OptionGroupName": inst["OptionGroupMemberships"][0]["OptionGroupName"],
            "PercentProgress": 100,
            "StorageType": inst["StorageType"],
            "Encrypted": inst["StorageEncrypted"],
            "IAMDatabaseAuthenticationEnabled": inst["IAMDatabaseAuthenticationEnabled"],
            "DbiResourceId": inst["DbiResourceId"],
            "SnapshotTarget": "region",
            "_class": inst["DBInstanceClass"],
            "_database": inst["DBName"],
            "OriginalSnapshotCreateTime": self.now(),
            "ProcessorFeatures": [],
        });
        self.insert(ctx, SNAPSHOT, snap, body, b)
    }

    fn cluster_snapshot_of(
        &self,
        ctx: &RequestContext,
        snap: &str,
        c: &Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let body = json!({
            "DBClusterIdentifier": c["DBClusterIdentifier"],
            "AvailabilityZones": c["AvailabilityZones"],
            "SnapshotCreateTime": self.now(),
            "Engine": c["Engine"],
            "EngineMode": c["EngineMode"],
            "AllocatedStorage": 0,
            "Status": "available",
            "Port": c["Port"],
            "VpcId": "vpc-default",
            "ClusterCreateTime": c["ClusterCreateTime"],
            "MasterUsername": c["MasterUsername"],
            "EngineVersion": c["EngineVersion"],
            "LicenseModel": c["Engine"],
            "SnapshotType": "manual",
            "PercentProgress": 100,
            "StorageEncrypted": c["StorageEncrypted"],
            "IAMDatabaseAuthenticationEnabled": false,
            "DbClusterResourceId": c["DbClusterResourceId"],
            "StorageType": c["StorageType"],
            "MasterUsername": c["MasterUsername"],
            "Port": c["Port"],
            "_database": c["DatabaseName"],
        });
        self.insert(ctx, CLUSTER_SNAPSHOT, snap, body, b)
    }

    fn instance(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
        local: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "DBInstanceIdentifier");
        let lower = id.to_ascii_lowercase();
        match op {
            "CreateDBInstance" => {
                let cluster = match opt_str(b, "DBClusterIdentifier") {
                    Some(c) => Some(self.find(ctx, CLUSTER, c)?.body),
                    None => None,
                };
                if cluster.is_none()
                    && !b.get("MasterUsername").is_some_and(|v| !v.is_null())
                    && !str_of(b, "Engine").starts_with("aurora")
                {
                    return Err(invalid(
                        "The parameter MasterUsername must be provided and must not be blank.",
                    ));
                }
                family::check_member(opt_str(b, "Engine"), cluster.as_ref())?;
                let local = local
                    .cloned()
                    .or_else(|| cluster.as_ref().and_then(|c| c.get("_local").cloned()));
                let mut body = self.instance_body(ctx, id, b, cluster.as_ref(), local.as_ref())?;
                self.apply_option_group(ctx, &mut body, b)?;
                let v = self.insert(ctx, INSTANCE, id, body, b)?;
                if let Some(c) = opt_str(b, "DBClusterIdentifier") {
                    self.set_members(ctx, c, Some(&lower), None)?;
                }
                Ok(json!({ "DBInstance": v }))
            }
            "CreateDBInstanceReadReplica" => {
                let source = self
                    .find(ctx, INSTANCE, str_of(b, "SourceDBInstanceIdentifier"))?
                    .body;
                let mut base = source.clone();
                for k in [
                    "DBInstanceClass",
                    "AvailabilityZone",
                    "Port",
                    "PubliclyAccessible",
                    "StorageType",
                    "DBParameterGroupName",
                ] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        base[k] = v.clone();
                    }
                }
                base["DBSubnetGroupName"] = source["DBSubnetGroup"]["DBSubnetGroupName"].clone();
                if base["DBSubnetGroupName"] == "default" {
                    base["DBSubnetGroupName"] = Value::Null;
                }
                base["VpcSecurityGroupIds"] =
                    b.get("VpcSecurityGroupIds").cloned().unwrap_or_else(|| {
                        json!(source["VpcSecurityGroups"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|g| g["VpcSecurityGroupId"].clone())
                            .collect::<Vec<_>>())
                    });
                base["Tags"] = b.get("Tags").cloned().unwrap_or(Value::Null);
                let local = source.get("_local").cloned();
                let mut body = self.instance_body(ctx, id, &base, None, local.as_ref())?;
                self.apply_option_group(ctx, &mut body, b)?;
                body["ReadReplicaSourceDBInstanceIdentifier"] =
                    source["DBInstanceIdentifier"].clone();
                body["MasterUsername"] = source["MasterUsername"].clone();
                body["StorageEncrypted"] = source["StorageEncrypted"].clone();
                let v = self.insert(ctx, INSTANCE, id, body, &base)?;
                self.set_replicas(
                    ctx,
                    str_of(&source, "DBInstanceIdentifier"),
                    Some(&lower),
                    None,
                )?;
                Ok(json!({ "DBInstance": v }))
            }
            "ModifyDBInstance" => {
                let rec = self.find(ctx, INSTANCE, id)?;
                let mut body = rec.body.clone();
                Self::modify_instance(&mut body, b);
                self.apply_option_group(ctx, &mut body, b)?;
                if let Some(g) = opt_str(b, "DBSubnetGroupName") {
                    body["DBSubnetGroup"] = self.subnet_group_summary(ctx, Some(g))?;
                }
                Ok(json!({ "DBInstance": self.update(ctx, rec, body)? }))
            }
            "RebootDBInstance" | "StartDBInstance" | "StopDBInstance" => {
                let rec = self.find(ctx, INSTANCE, id)?;
                let status = str_of(&rec.body, "DBInstanceStatus");
                let ok = match op {
                    "StartDBInstance" => status == "stopped",
                    _ => status == "available",
                };
                if !ok {
                    return Err(fault(
                        "InvalidDBInstanceState",
                        400,
                        format!("Instance {lower} is not in a valid state for this operation (status: {status})."),
                    ));
                }
                let mut body = rec.body.clone();
                body["DBInstanceStatus"] = json!(if op == "StopDBInstance" {
                    "stopped"
                } else {
                    "available"
                });
                Ok(json!({ "DBInstance": self.update(ctx, rec, body)? }))
            }
            "DeleteDBInstance" => {
                let rec = self.find(ctx, INSTANCE, id)?;
                if rec.body["DeletionProtection"] == true {
                    return Err(combination("Cannot delete protected DB Instance, please disable deletion protection and try again."));
                }
                let in_cluster = opt_str(&rec.body, "DBClusterIdentifier").map(str::to_string);
                let final_snap = opt_str(b, "FinalDBSnapshotIdentifier");
                if in_cluster.is_none() {
                    match (bool_of(b, "SkipFinalSnapshot").unwrap_or(false), final_snap) {
                        (false, None) => {
                            return Err(combination("FinalDBSnapshotIdentifier is required unless SkipFinalSnapshot is specified."))
                        }
                        (true, Some(_)) => {
                            return Err(combination("Cannot specify both SkipFinalSnapshot and FinalDBSnapshotIdentifier."))
                        }
                        (false, Some(s)) => {
                            self.snapshot_of(ctx, s, &rec.body, &json!({}))?;
                        }
                        _ => {}
                    }
                }
                let mut body = self.remove(ctx, INSTANCE, id)?;
                if let Some(c) = in_cluster {
                    self.set_members(ctx, &c, None, Some(&lower))?;
                }
                if let Some(src) = opt_str(&body, "ReadReplicaSourceDBInstanceIdentifier") {
                    self.set_replicas(ctx, src, None, Some(&lower))?;
                }
                for r in strings(body.get("ReadReplicaDBInstanceIdentifiers")) {
                    if let Some(rr) = self.get(ctx, INSTANCE, &r) {
                        let mut rb = rr.body.clone();
                        if let Some(o) = rb.as_object_mut() {
                            o.remove("ReadReplicaSourceDBInstanceIdentifier");
                        }
                        self.engine.replace(&ctx.sandbox, rr, rb)?;
                    }
                }
                body["DBInstanceStatus"] = json!("deleting");
                Ok(json!({ "DBInstance": public(body) }))
            }
            _ => {
                let filters = items(b.get("Filters"));
                let list =
                    self.describe(ctx, INSTANCE, opt_str(b, "DBInstanceIdentifier"), |v| {
                        filters.iter().all(|f| {
                            let values = strings(f.get("Values"));
                            let field = match str_of(f, "Name") {
                                "db-cluster-id" => "DBClusterIdentifier",
                                "db-instance-id" => "DBInstanceIdentifier",
                                "engine" => "Engine",
                                "dbi-resource-id" => "DbiResourceId",
                                _ => return true,
                            };
                            values.iter().any(|x| {
                                v[field] == x.as_str() || v[field_arn(field)] == x.as_str()
                            })
                        })
                    })?;
                Ok(json!({ "DBInstances": list }))
            }
        }
    }

    fn cluster(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
        local: Option<&Value>,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "DBClusterIdentifier");
        match op {
            "CreateDBCluster" => {
                let (_, region) = account_region(ctx);
                let engine = opt_str(b, "Engine").ok_or_else(|| {
                    fault(
                        "MissingParameter",
                        400,
                        "The request must contain the parameter Engine",
                    )
                })?;
                let info = engine_info(engine, opt_str(b, "EngineVersion"));
                let port = local
                    .and_then(|l| l["Port"].as_i64())
                    .or_else(|| int_of(b, "Port"))
                    .unwrap_or(i64::from(info.port));
                let suffix = self.suffix();
                let lower = id.to_ascii_lowercase();
                let (writer, reader) = match local.and_then(|l| l["Address"].as_str()) {
                    Some(a) => (a.to_string(), a.to_string()),
                    None => (
                        format!("{lower}.cluster-{suffix}.{region}.rds.amazonaws.com"),
                        format!("{lower}.cluster-ro-{suffix}.{region}.rds.amazonaws.com"),
                    ),
                };
                if let Some(g) = opt_str(b, "DBSubnetGroupName") {
                    self.find(ctx, SUBNET_GROUP, g)?;
                }
                let zones = strings(b.get("AvailabilityZones"));
                let zones = if zones.is_empty() {
                    ["a", "b", "c"]
                        .iter()
                        .map(|z| format!("{region}{z}"))
                        .collect()
                } else {
                    zones
                };
                let mut body = json!({
                    "AllocatedStorage": 1,
                    "AvailabilityZones": zones,
                    "BackupRetentionPeriod": int_of(b, "BackupRetentionPeriod").unwrap_or(1),
                    "DBClusterParameterGroup": b.get("DBClusterParameterGroupName").cloned().unwrap_or_else(|| json!(format!("default.{}", info.family))),
                    "DBSubnetGroup": b.get("DBSubnetGroupName").cloned().unwrap_or(json!("default")),
                    "Status": "available",
                    "EarliestRestorableTime": self.now(),
                    "Endpoint": writer,
                    "ReaderEndpoint": reader,
                    "MultiAZ": false,
                    "Engine": engine,
                    "EngineVersion": info.version,
                    "LatestRestorableTime": self.now(),
                    "Port": port,
                    "MasterUsername": b["MasterUsername"],
                    "PreferredBackupWindow": b.get("PreferredBackupWindow").cloned().unwrap_or(json!("03:00-04:00")),
                    "PreferredMaintenanceWindow": b.get("PreferredMaintenanceWindow").cloned().unwrap_or(json!("sun:05:00-sun:06:00")),
                    "ReadReplicaIdentifiers": [],
                    "DBClusterMembers": [],
                    "VpcSecurityGroups": Self::security_groups(b),
                    "HostedZoneId": HOSTED_ZONE,
                    "StorageEncrypted": bool_of(b, "StorageEncrypted").unwrap_or(false),
                    "DbClusterResourceId": format!("cluster-{}", self.host.ids.alnum(26).to_ascii_uppercase()),
                    "AssociatedRoles": [],
                    "IAMDatabaseAuthenticationEnabled": bool_of(b, "EnableIAMDatabaseAuthentication").unwrap_or(false),
                    "ClusterCreateTime": self.now(),
                    "EngineMode": b.get("EngineMode").cloned().unwrap_or(json!("provisioned")),
                    "DeletionProtection": bool_of(b, "DeletionProtection").unwrap_or(false),
                    "HttpEndpointEnabled": bool_of(b, "EnableHttpEndpoint").unwrap_or(false),
                    "CopyTagsToSnapshot": bool_of(b, "CopyTagsToSnapshot").unwrap_or(false),
                    "CrossAccountClone": false,
                    "DomainMemberships": [],
                    "EnabledCloudwatchLogsExports": strings(b.get("EnableCloudwatchLogsExports")),
                    "StorageType": b.get("StorageType").cloned().unwrap_or(json!("aurora")),
                    "NetworkType": b.get("NetworkType").cloned().unwrap_or(json!("IPV4")),
                    "AutoMinorVersionUpgrade": true,
                    "EngineLifecycleSupport": "open-source-rds-extended-support",
                });
                copy(
                    &mut body,
                    b,
                    &[
                        "DatabaseName",
                        "KmsKeyId",
                        "ServerlessV2ScalingConfiguration",
                    ],
                );
                if let Some(l) = local {
                    body["_local"] = l.clone();
                }
                family::shape_cluster(engine, b, &mut body);
                let global = opt_str(b, "GlobalClusterIdentifier").map(str::to_ascii_lowercase);
                if let Some(g) = &global {
                    self.may_join(ctx, g, engine)?;
                    body["GlobalClusterIdentifier"] = json!(g);
                }
                let v = self.insert(ctx, CLUSTER, id, body, b)?;
                if let Some(g) = &global {
                    self.join(ctx, g, str_of(&v, "DBClusterArn"))?;
                }
                Ok(json!({ "DBCluster": v }))
            }
            "ModifyDBCluster" => {
                let rec = self.find(ctx, CLUSTER, id)?;
                let mut body = rec.body.clone();
                copy(
                    &mut body,
                    b,
                    &[
                        "EngineVersion",
                        "PreferredBackupWindow",
                        "PreferredMaintenanceWindow",
                        "ServerlessV2ScalingConfiguration",
                        "StorageType",
                    ],
                );
                if let Some(n) = int_of(b, "BackupRetentionPeriod") {
                    body["BackupRetentionPeriod"] = json!(n);
                }
                for (k, field) in [
                    ("DeletionProtection", "DeletionProtection"),
                    ("CopyTagsToSnapshot", "CopyTagsToSnapshot"),
                    (
                        "EnableIAMDatabaseAuthentication",
                        "IAMDatabaseAuthenticationEnabled",
                    ),
                    ("EnableHttpEndpoint", "HttpEndpointEnabled"),
                ] {
                    if let Some(v) = bool_of(b, k) {
                        body[field] = json!(v);
                    }
                }
                if let Some(pg) = opt_str(b, "DBClusterParameterGroupName") {
                    body["DBClusterParameterGroup"] = json!(pg);
                }
                if !strings(b.get("VpcSecurityGroupIds")).is_empty() {
                    body["VpcSecurityGroups"] = json!(Self::security_groups(b));
                }
                if let Some(c) = b.get("CloudwatchLogsExportConfiguration") {
                    let mut logs = strings(body.get("EnabledCloudwatchLogsExports"));
                    let disable = strings(c.get("DisableLogTypes"));
                    logs.retain(|l| !disable.contains(l));
                    logs.extend(
                        strings(c.get("EnableLogTypes"))
                            .into_iter()
                            .filter(|l| !disable.contains(l)),
                    );
                    logs.dedup();
                    body["EnabledCloudwatchLogsExports"] = json!(logs);
                }
                Ok(json!({ "DBCluster": self.update(ctx, rec, body)? }))
            }
            "StartDBCluster" | "StopDBCluster" | "FailoverDBCluster" => {
                let rec = self.find(ctx, CLUSTER, id)?;
                let mut body = rec.body.clone();
                match op {
                    "FailoverDBCluster" => {
                        let target =
                            opt_str(b, "TargetDBInstanceIdentifier").map(str::to_ascii_lowercase);
                        let mut members = items(body.get("DBClusterMembers"));
                        let next = target.or_else(|| {
                            members
                                .iter()
                                .find(|m| m["IsClusterWriter"] != true)
                                .and_then(|m| {
                                    m["DBInstanceIdentifier"].as_str().map(str::to_string)
                                })
                        });
                        if let Some(n) = next {
                            for m in &mut members {
                                m["IsClusterWriter"] =
                                    json!(m["DBInstanceIdentifier"] == n.as_str());
                            }
                        }
                        body["DBClusterMembers"] = json!(members);
                    }
                    _ => {
                        let stop = op == "StopDBCluster";
                        let expected = if stop { "available" } else { "stopped" };
                        if body["Status"] != expected {
                            return Err(fault(
                                "InvalidDBClusterStateFault",
                                400,
                                format!(
                                    "DbCluster {} is in {} state.",
                                    body["DBClusterIdentifier"].as_str().unwrap_or(id),
                                    body["Status"].as_str().unwrap_or("")
                                ),
                            ));
                        }
                        body["Status"] = json!(if stop { "stopped" } else { "available" });
                    }
                }
                Ok(json!({ "DBCluster": self.update(ctx, rec, body)? }))
            }
            "DeleteDBCluster" => {
                let rec = self.find(ctx, CLUSTER, id)?;
                if rec.body["DeletionProtection"] == true {
                    return Err(combination("Cannot delete protected Cluster, please disable deletion protection and try again."));
                }
                if self.in_global_cluster(ctx, str_of(&rec.body, "DBClusterArn")) {
                    return Err(fault(
                        "InvalidDBClusterStateFault",
                        400,
                        "Remove the cluster from its global cluster before deleting it.",
                    ));
                }
                let shard_groups = self.all(ctx, SHARD_GROUP);
                if shard_groups
                    .iter()
                    .any(|g| g.body["DBClusterIdentifier"] == rec.body["DBClusterIdentifier"])
                {
                    return Err(fault(
                        "InvalidDBClusterStateFault",
                        400,
                        "Delete the cluster's DB shard group before the cluster.",
                    ));
                }
                if !items(rec.body.get("DBClusterMembers")).is_empty() {
                    return Err(fault(
                        "InvalidDBClusterStateFault",
                        400,
                        "Cluster cannot be deleted, it still contains DB instances in non-deleting state.",
                    ));
                }
                match (bool_of(b, "SkipFinalSnapshot").unwrap_or(false), opt_str(b, "FinalDBSnapshotIdentifier")) {
                    (false, None) => {
                        return Err(combination("FinalDBSnapshotIdentifier is required unless SkipFinalSnapshot is specified."))
                    }
                    (false, Some(s)) => {
                        self.cluster_snapshot_of(ctx, s, &rec.body, &json!({}))?;
                    }
                    _ => {}
                }
                let mut body = self.remove(ctx, CLUSTER, id)?;
                for e in self.all(ctx, CLUSTER_ENDPOINT) {
                    if e.body["DBClusterIdentifier"] == body["DBClusterIdentifier"] {
                        self.engine.delete(&ctx.sandbox, CLUSTER_ENDPOINT.ty, &e.id);
                    }
                }
                body["Status"] = json!("deleting");
                Ok(json!({ "DBCluster": public(body) }))
            }
            _ => {
                let filters = items(b.get("Filters"));
                let list = self.describe(ctx, CLUSTER, opt_str(b, "DBClusterIdentifier"), |v| {
                    filters.iter().all(|f| {
                        let values = strings(f.get("Values"));
                        let field = match str_of(f, "Name") {
                            "db-cluster-id" => "DBClusterIdentifier",
                            "engine" => "Engine",
                            "db-cluster-resource-id" => "DbClusterResourceId",
                            _ => return true,
                        };
                        values
                            .iter()
                            .any(|x| v[field] == x.as_str() || v["DBClusterArn"] == x.as_str())
                    })
                })?;
                Ok(json!({ "DBClusters": list }))
            }
        }
    }

    fn snapshot(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let cluster = op.contains("DBCluster");
        let kind = if cluster { CLUSTER_SNAPSHOT } else { SNAPSHOT };
        let wrap = if cluster {
            "DBClusterSnapshot"
        } else {
            "DBSnapshot"
        };
        let name = str_of(b, kind.id_field);
        match op {
            "CreateDBSnapshot" => {
                let inst = self
                    .find(ctx, INSTANCE, str_of(b, "DBInstanceIdentifier"))?
                    .body;
                Ok(json!({ wrap: self.snapshot_of(ctx, name, &inst, b)? }))
            }
            "CreateDBClusterSnapshot" => {
                let c = self
                    .find(ctx, CLUSTER, str_of(b, "DBClusterIdentifier"))?
                    .body;
                Ok(json!({ wrap: self.cluster_snapshot_of(ctx, name, &c, b)? }))
            }
            o if o.starts_with("Delete") => {
                let mut body = public(self.remove(ctx, kind, name)?);
                body["Status"] = json!("deleted");
                Ok(json!({ wrap: body }))
            }
            _ => {
                let owner = if cluster {
                    "DBClusterIdentifier"
                } else {
                    "DBInstanceIdentifier"
                };
                let by = opt_str(b, owner).map(str::to_ascii_lowercase);
                let ty = opt_str(b, "SnapshotType");
                let list = self.describe(ctx, kind, opt_str(b, kind.id_field), |v| {
                    by.as_deref().is_none_or(|o| v[owner] == o)
                        && ty.is_none_or(|t| v["SnapshotType"] == t)
                })?;
                Ok(json!({ format!("{wrap}s"): list }))
            }
        }
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        KINDS
            .iter()
            .find_map(|k| {
                self.all(ctx, *k)
                    .into_iter()
                    .find(|r| r.body[k.arn_field] == arn)
            })
            .ok_or_else(|| {
                let code = if arn.contains(":cluster:") {
                    "DBClusterNotFoundFault"
                } else if arn.contains(":db:") {
                    "DBInstanceNotFound"
                } else {
                    "InvalidParameterValue"
                };
                fault(code, 404, format!("The resource {arn} could not be found."))
            })
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let rec = self.by_arn(ctx, str_of(b, "ResourceName"))?;
        let mut tags = items(rec.body.get("TagList"));
        if op == "ListTagsForResource" {
            return Ok(json!({ "TagList": tags }));
        }
        let mut body = rec.body.clone();
        if op == "AddTagsToResource" {
            for t in items(b.get("Tags")) {
                tags.retain(|x| x["Key"] != t["Key"]);
                tags.push(t);
            }
        } else {
            let keys = strings(b.get("TagKeys"));
            tags.retain(|x| !keys.iter().any(|k| x["Key"] == k.as_str()));
        }
        body["TagList"] = json!(tags);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn engine_versions(b: &Value) -> Value {
        let catalog: &[(&str, &[&str])] = &[
            ("postgres", &["13.16", "14.13", "15.8", "16.4", "17.2"]),
            ("mysql", &["5.7.44", "8.0.39", "8.4.3"]),
            ("mariadb", &["10.6.19", "10.11.9", "11.4.3"]),
            ("aurora-postgresql", &["14.12", "15.7", "16.4"]),
            (
                "aurora-mysql",
                &["5.7.mysql_aurora.2.12.2", "8.0.mysql_aurora.3.07.1"],
            ),
            ("sqlserver-ex", &["15.00.4385.2.v1", "16.00.4135.4.v1"]),
            ("sqlserver-se", &["15.00.4385.2.v1", "16.00.4135.4.v1"]),
            ("docdb", &["3.6.0", "4.0.0", "5.0.0"]),
            ("neptune", &["1.2.1.0", "1.3.5.0", "1.4.5.1"]),
        ];
        let want_engine = opt_str(b, "Engine");
        let want_version = opt_str(b, "EngineVersion");
        let want_family = opt_str(b, "DBParameterGroupFamily");
        let mut out = Vec::new();
        for (e, versions) in catalog {
            if want_engine.is_some_and(|w| w != *e) {
                continue;
            }
            let matching: Vec<&&str> = versions
                .iter()
                .filter(|v| {
                    want_version.is_none_or(|w| **v == w || v.starts_with(&format!("{w}.")))
                })
                .filter(|v| want_family.is_none_or(|f| engine_info(e, Some(v)).family == f))
                .collect();
            let chosen: Vec<&&str> = if bool_of(b, "DefaultOnly") == Some(true) {
                matching.last().into_iter().copied().collect()
            } else {
                matching
            };
            for v in chosen {
                let info = engine_info(e, Some(v));
                out.push(json!({
                    "Engine": e, "EngineVersion": v, "DBParameterGroupFamily": info.family,
                    "DBEngineDescription": e, "DBEngineVersionDescription": format!("{e} {v}"),
                    "Status": "available", "SupportsReadReplica": true, "SupportedEngineModes": ["provisioned"],
                    "ValidUpgradeTarget": [], "SupportsLogExportsToCloudwatchLogs": true,
                }));
            }
        }
        json!({ "DBEngineVersions": out })
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
        local: Option<&Value>,
    ) -> Result<Value, CloudError> {
        match op {
            "DescribeEvents" => return self.describe_events(ctx, b),
            "DescribeOrderableDBInstanceOptions" => return self.orderable_options(ctx, b),
            "CopyDBSnapshot" | "CopyDBClusterSnapshot" => return self.copy_snapshot(ctx, op, b),
            "CopyDBParameterGroup" | "CopyDBClusterParameterGroup" => {
                return self.copy_parameter_group(ctx, op, b)
            }
            "RebootDBCluster" => return self.reboot_cluster(ctx, b),
            "PromoteReadReplica" => return self.promote(ctx, b),
            "RestoreDBInstanceFromDBSnapshot" | "RestoreDBClusterFromSnapshot" => {
                return self.restore(ctx, op, b)
            }
            "CreateOptionGroup"
            | "CopyOptionGroup"
            | "ModifyOptionGroup"
            | "DeleteOptionGroup"
            | "DescribeOptionGroups" => return self.option_groups(ctx, op, b),
            "DescribeOptionGroupOptions" => return self.option_group_options(b),
            "DescribeDBProxyTargetGroups"
            | "DescribeDBProxyTargets"
            | "ModifyDBProxyTargetGroup"
            | "RegisterDBProxyTargets"
            | "DeregisterDBProxyTargets" => return self.proxy_targets(ctx, op, b),
            "CreateDBProxyEndpoint" | "DeleteDBProxyEndpoint" | "DescribeDBProxyEndpoints" => {
                return self.proxy_endpoints(ctx, op, b)
            }
            "CreateDBProxy" | "DeleteDBProxy" | "DescribeDBProxies" => {
                return self.proxies(ctx, op, b)
            }
            "CreateDBClusterEndpoint"
            | "ModifyDBClusterEndpoint"
            | "DeleteDBClusterEndpoint"
            | "DescribeDBClusterEndpoints" => return self.cluster_endpoints(ctx, op, b),
            "CreateDBShardGroup"
            | "ModifyDBShardGroup"
            | "DeleteDBShardGroup"
            | "RebootDBShardGroup"
            | "DescribeDBShardGroups" => return self.shard_groups(ctx, op, b),
            "AddRoleToDBCluster"
            | "AddRoleToDBInstance"
            | "RemoveRoleFromDBCluster"
            | "RemoveRoleFromDBInstance" => return self.roles(ctx, op, b),
            "DescribeCertificates" | "ModifyCertificates" => return self.certificates(ctx, op, b),
            "EnableHttpEndpoint" | "DisableHttpEndpoint" => return self.http_endpoint(ctx, op, b),
            "ModifyCurrentDBClusterCapacity" => return self.capacity(ctx, b),
            "CreateGlobalCluster"
            | "ModifyGlobalCluster"
            | "DeleteGlobalCluster"
            | "DescribeGlobalClusters"
            | "FailoverGlobalCluster"
            | "RemoveFromGlobalCluster" => return self.global_clusters(ctx, op, b),
            "CreateEventSubscription"
            | "DeleteEventSubscription"
            | "DescribeEventSubscriptions" => return self.subscriptions(ctx, op, b),
            "DescribeEventCategories" => return self.event_categories(b),
            _ => {}
        }
        if op.contains("DBSubnetGroup") {
            return self.subnet_group(ctx, op, b);
        }
        if op.contains("ParameterGroup") || op.ends_with("Parameters") {
            return self.parameter_group(ctx, op, b);
        }
        if op.contains("Snapshot") {
            return self.snapshot(ctx, op, b);
        }
        if op.contains("DBInstance") {
            return self.instance(ctx, op, b, local);
        }
        // Restores bypass this: they carry no password, as the snapshot's applies.
        if op == "CreateDBCluster" {
            family::check_cluster(str_of(b, "Engine"), b)?;
        }
        if op == "ModifyDBCluster" && opt_str(b, "MasterUserPassword").is_some() {
            let id = str_of(b, "DBClusterIdentifier");
            let cluster = self.find(ctx, CLUSTER, id)?.body;
            if cluster["Engine"] == "docdb" && cluster.get("_local").is_some() {
                return Err(combination(
                    "MCLE cannot change the password of a running DocumentDB server.",
                ));
            }
        }
        if op.contains("DBCluster") {
            return self.cluster(ctx, op, b, local);
        }
        match op {
            "AddTagsToResource" | "RemoveTagsFromResource" | "ListTagsForResource" => {
                self.tags(ctx, op, b)
            }
            "DescribeDBEngineVersions" => Ok(Self::engine_versions(b)),
            other => Err(CloudError::not_implemented("rds", other)),
        }
    }

    fn server_key(ctx: &RequestContext, kind: Kind, id: &str) -> String {
        format!("{}/rds/{}/{}", ctx.sandbox.0, kind.ty, Self::key(ctx, id))
    }

    /// The resource that owns a server: standalone instances and clusters.
    fn server_target(op: &str, b: &Value) -> Option<(Kind, String)> {
        match op {
            "CreateDBInstance" | "DeleteDBInstance"
                if b.get("DBClusterIdentifier").is_none_or(Value::is_null) =>
            {
                Some((INSTANCE, str_of(b, "DBInstanceIdentifier").to_string()))
            }
            "CreateDBCluster" | "DeleteDBCluster" => {
                Some((CLUSTER, str_of(b, "DBClusterIdentifier").to_string()))
            }
            _ => None,
        }
    }

    async fn serve(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let servers = DbServers::of(&self.host);
        let target = Self::server_target(op, b);
        let mut local = None;
        let mut started = None;
        if let (Some((kind, id)), true) = (&target, op.starts_with("Create")) {
            let engine = str_of(b, "Engine");
            let info = engine_info(engine, opt_str(b, "EngineVersion"));
            if let Some(server) = info.server.filter(|s| servers.active(*s)) {
                if self.get(ctx, *kind, id).is_none() {
                    let mut spec = Spec::new(server)
                        .version(server_version(engine, &info.version))
                        .user(str_of(b, "MasterUsername"))
                        .password(str_of(b, "MasterUserPassword"));
                    let db = opt_str(b, "DBName").or_else(|| opt_str(b, "DatabaseName"));
                    if let (Some(d), false) = (db, server == Engine::SqlServer) {
                        spec = spec.database(d);
                    }
                    family::check_server(engine, b)?;
                    spec = family::server_spec(spec);
                    let key = Self::server_key(ctx, *kind, id);
                    if let Some(ep) = servers
                        .ensure(&key, &spec)
                        .await
                        .map_err(CloudError::internal)?
                    {
                        family::announce(id, &ep, &servers.ports(&key));
                        local = Some(json!({"Address": ep.host, "Port": ep.port}));
                        started = Some(key);
                    }
                }
            }
        }
        if op.starts_with("Restore") {
            let snapshot = self.restored_engine(ctx, op, b)?;
            let info = engine_info(str_of(&snapshot, "Engine"), None);
            if info.server.is_some_and(|s| servers.active(s)) {
                return Err(combination(
                    "MCLE does not restore data, so it cannot restore into a running database.",
                ));
            }
        }
        let result = {
            // One change at a time: a handler reads records, changes them and writes them back.
            let _turn = TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = self.handle(ctx, op, b, local.as_ref());
            if let Ok(value) = &result {
                self.note(ctx, op, value);
            }
            result
        };
        match (&result, &target) {
            (Err(_), _) => {
                if let Some(key) = started {
                    servers.release(&key).await;
                }
            }
            (Ok(_), Some((kind, id))) if op.starts_with("Delete") => {
                servers.release(&Self::server_key(ctx, *kind, id)).await;
            }
            _ => {}
        }
        if let (Ok(_), Some(password)) = (&result, opt_str(b, "MasterUserPassword")) {
            let (kind, field) = match op {
                "ModifyDBInstance" => (INSTANCE, "DBInstanceIdentifier"),
                "ModifyDBCluster" => (CLUSTER, "DBClusterIdentifier"),
                _ => return result,
            };
            let id = str_of(b, field);
            let user = self.find(ctx, kind, id)?.body["MasterUsername"].clone();
            let key = Self::server_key(ctx, kind, id);
            servers
                .create_user(&key, user.as_str().unwrap_or_default(), password)
                .await
                .map_err(CloudError::internal)?;
        }
        result
    }
}

fn field_arn(field: &str) -> &'static str {
    match field {
        "DBClusterIdentifier" => "DBClusterArn",
        _ => "DBInstanceArn",
    }
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Rds {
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
        let value = self.serve(ctx, meta.name, &input.body).await?;
        let res = gen::CRUD_RESOURCES.first();
        let hint = |k: &str| res.and_then(|r| r.hint(k));
        let style = xml::Style {
            default_item: "member",
            hint: &hint,
            rename: xml::same,
            wire: false,
        };
        Ok(query::render_with(
            meta.name,
            NS,
            &ctx.request_id,
            &value,
            &style,
        ))
    }
}
