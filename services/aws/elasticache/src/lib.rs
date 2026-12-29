#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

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

const NS: &str = "http://elasticache.amazonaws.com/doc/2015-02-02/";
/// EC2's subnet records, read to report a subnet group's VPC and zones.
const EC2_SUBNET: &str = "subnet";

/// Subnet groups, parameter groups, cache clusters, replication groups (with their member
/// clusters) and serverless caches. Everything is `available` as soon as it is created.
pub struct ElastiCache {
    engine: CrudEngine,
    host: Host,
    membership: std::sync::Mutex<()>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(ElastiCache {
        engine: CrudEngine::new(host),
        host: host.clone(),
        membership: std::sync::Mutex::new(()),
    })
}

#[derive(Clone, Copy)]
struct Kind {
    ty: &'static str,
    id_field: &'static str,
    arn_segment: &'static str,
    not_found: (&'static str, u16),
    exists: &'static str,
}

const SUBNET_GROUP: Kind = Kind {
    ty: "cache-subnet-group",
    id_field: "CacheSubnetGroupName",
    arn_segment: "subnetgroup",
    not_found: ("CacheSubnetGroupNotFoundFault", 400),
    exists: "CacheSubnetGroupAlreadyExists",
};
const PARAMETER_GROUP: Kind = Kind {
    ty: "cache-parameter-group",
    id_field: "CacheParameterGroupName",
    arn_segment: "parametergroup",
    not_found: ("CacheParameterGroupNotFound", 404),
    exists: "CacheParameterGroupAlreadyExists",
};
const CLUSTER: Kind = Kind {
    ty: "cache-cluster",
    id_field: "CacheClusterId",
    arn_segment: "cluster",
    not_found: ("CacheClusterNotFound", 404),
    exists: "CacheClusterAlreadyExists",
};
const REPLICATION_GROUP: Kind = Kind {
    ty: "replication-group",
    id_field: "ReplicationGroupId",
    arn_segment: "replicationgroup",
    not_found: ("ReplicationGroupNotFoundFault", 404),
    exists: "ReplicationGroupAlreadyExists",
};
const SERVERLESS: Kind = Kind {
    ty: "serverless-cache",
    id_field: "ServerlessCacheName",
    arn_segment: "serverlesscache",
    not_found: ("ServerlessCacheNotFoundFault", 404),
    exists: "ServerlessCacheAlreadyExistsFault",
};
/// Every region has a built-in user named "default" that user groups may list.
const DEFAULT_USER: &str = "default";

const USER: Kind = Kind {
    ty: "user",
    id_field: "UserId",
    arn_segment: "user",
    not_found: ("UserNotFound", 404),
    exists: "UserAlreadyExists",
};
const USER_GROUP: Kind = Kind {
    ty: "user-group",
    id_field: "UserGroupId",
    arn_segment: "usergroup",
    not_found: ("UserGroupNotFound", 404),
    exists: "UserGroupAlreadyExists",
};
const KINDS: [Kind; 7] = [
    SUBNET_GROUP,
    PARAMETER_GROUP,
    CLUSTER,
    REPLICATION_GROUP,
    SERVERLESS,
    USER,
    USER_GROUP,
];

fn fault(code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    let kind = match status {
        404 => ErrorKind::NotFound,
        _ if code.contains("AlreadyExists") => ErrorKind::AlreadyExists,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    fault("InvalidParameterValue", 400, msg)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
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

/// A representative subset of the engine parameters a cache parameter group reports.
/// (name, default, data type, change type, minimum engine version).
type ParameterDefault = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

fn default_parameters(family: &str) -> &'static [ParameterDefault] {
    if family.starts_with("memcached") {
        &[
            ("max_item_size", "1048576", "integer", "immediate", "1.4.5"),
            ("chunk_size", "48", "integer", "immediate", "1.4.5"),
            (
                "chunk_size_growth_factor",
                "1.25",
                "float",
                "immediate",
                "1.4.5",
            ),
            ("cas_disabled", "0", "boolean", "immediate", "1.4.5"),
        ]
    } else {
        &[
            (
                "maxmemory-policy",
                "volatile-lru",
                "string",
                "immediate",
                "2.6.13",
            ),
            ("timeout", "0", "integer", "immediate", "2.6.13"),
            ("tcp-keepalive", "300", "integer", "immediate", "2.8.6"),
            ("databases", "16", "integer", "requires-reboot", "2.6.13"),
            ("notify-keyspace-events", "", "string", "immediate", "2.8.6"),
        ]
    }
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

/// Engine defaults: version, parameter group family and port.
fn engine_defaults(engine: &str, version: Option<&str>) -> (String, String, u16) {
    match engine {
        "memcached" => {
            let v = version.unwrap_or("1.6.22").to_string();
            let family = format!(
                "memcached{}",
                v.split('.').take(2).collect::<Vec<_>>().join(".")
            );
            (v, family, 11211)
        }
        "valkey" => {
            let v = version.unwrap_or("8.0").to_string();
            let major = v.split('.').next().unwrap_or("8").to_string();
            (v, format!("valkey{major}"), 6379)
        }
        _ => {
            let v = version.unwrap_or("7.1").to_string();
            let major = v.split('.').next().unwrap_or("7").to_string();
            let family = if major.parse::<u32>().unwrap_or(7) >= 7 {
                format!("redis{major}")
            } else {
                format!("redis{major}.x")
            };
            let v = if v.ends_with(".x") {
                format!("{major}.2.6")
            } else {
                v
            };
            (v, family, 6379)
        }
    }
}

fn copy(dst: &mut Value, src: &Value, keys: &[&str]) {
    for k in keys {
        if let Some(v) = src.get(*k).filter(|v| !v.is_null()) {
            dst[*k] = v.clone();
        }
    }
}

impl ElastiCache {
    fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    fn arn(ctx: &RequestContext, kind: Kind, name: &str) -> String {
        let (account, region) = account_region(ctx);
        format!(
            "arn:aws:elasticache:{region}:{account}:{}:{name}",
            kind.arn_segment
        )
    }

    fn key(ctx: &RequestContext, name: &str) -> String {
        format!("{}/{}", parent(ctx), name.to_ascii_lowercase())
    }

    fn find(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, name))
            .ok_or_else(|| {
                fault(
                    kind.not_found.0,
                    kind.not_found.1,
                    format!("{} {name} not found.", kind.id_field),
                )
            })
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        name: &str,
        mut body: Value,
        tags: Vec<Value>,
    ) -> Result<Value, CloudError> {
        if self
            .engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, name))
            .is_some()
        {
            return Err(fault(
                kind.exists,
                400,
                format!("{} {name} already exists.", kind.id_field),
            ));
        }
        body["ARN"] = json!(Self::arn(ctx, kind, name));
        body["_tags"] = json!(tags);
        let t = CrudTarget {
            id: Self::key(ctx, name),
            name: name.to_string(),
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

    fn describe(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        name: Option<&str>,
        field: &str,
    ) -> Result<Value, CloudError> {
        let list: Vec<Value> = match name.filter(|n| !n.is_empty()) {
            Some(n) => vec![public(self.find(ctx, kind, n)?.body)],
            None => self
                .all(ctx, kind)
                .into_iter()
                .map(|r| public(r.body))
                .collect(),
        };
        Ok(json!({ field: list }))
    }

    fn remove(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Result<Value, CloudError> {
        let rec = self.find(ctx, kind, name)?;
        self.engine.delete(&ctx.sandbox, kind.ty, &rec.id);
        Ok(public(rec.body))
    }

    fn subnets(&self, ctx: &RequestContext, ids: &[String]) -> (Value, Vec<Value>) {
        let (_, region) = account_region(ctx);
        let mut vpc = Value::Null;
        let subnets = ids
            .iter()
            .map(|id| {
                let rec = self
                    .engine
                    .get(&ctx.sandbox, EC2_SUBNET, &format!("{}/{id}", parent(ctx)));
                let az = rec
                    .as_ref()
                    .map(|r| r.body["AvailabilityZone"].clone())
                    .unwrap_or(json!(format!("{region}a")));
                if let Some(r) = &rec {
                    vpc = r.body["VpcId"].clone();
                }
                json!({"SubnetIdentifier": id, "SubnetAvailabilityZone": {"Name": az}, "SupportedNetworkTypes": ["ipv4"]})
            })
            .collect();
        (vpc, subnets)
    }

    fn subnet_group(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "CacheSubnetGroupName");
        match op {
            "CreateCacheSubnetGroup" => {
                let ids = strings(b.get("SubnetIds"));
                if ids.is_empty() {
                    return Err(invalid("At least one subnet ID must be specified."));
                }
                let (vpc, subnets) = self.subnets(ctx, &ids);
                let body = json!({
                    "CacheSubnetGroupName": name,
                    "CacheSubnetGroupDescription": b["CacheSubnetGroupDescription"],
                    "VpcId": vpc,
                    "Subnets": subnets,
                    "SupportedNetworkTypes": ["ipv4"],
                });
                let g = self.insert(ctx, SUBNET_GROUP, name, body, items(b.get("Tags")))?;
                Ok(json!({ "CacheSubnetGroup": g }))
            }
            "ModifyCacheSubnetGroup" => {
                let rec = self.find(ctx, SUBNET_GROUP, name)?;
                let mut body = rec.body.clone();
                copy(&mut body, b, &["CacheSubnetGroupDescription"]);
                let ids = strings(b.get("SubnetIds"));
                if !ids.is_empty() {
                    let (vpc, subnets) = self.subnets(ctx, &ids);
                    body["VpcId"] = vpc;
                    body["Subnets"] = json!(subnets);
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "CacheSubnetGroup": public(rec.body) }))
            }
            "DeleteCacheSubnetGroup" => {
                let used = self
                    .all(ctx, CLUSTER)
                    .iter()
                    .any(|c| c.body["CacheSubnetGroupName"] == name);
                if used {
                    return Err(fault(
                        "CacheSubnetGroupInUse",
                        400,
                        format!("Cache subnet group {name} is currently in use."),
                    ));
                }
                self.remove(ctx, SUBNET_GROUP, name)?;
                Ok(json!({}))
            }
            _ => self.describe(ctx, SUBNET_GROUP, Some(name), "CacheSubnetGroups"),
        }
    }

    fn parameter_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "CacheParameterGroupName");
        match op {
            "CreateCacheParameterGroup" => {
                let body = json!({
                    "CacheParameterGroupName": name,
                    "CacheParameterGroupFamily": b["CacheParameterGroupFamily"],
                    "Description": b["Description"],
                    "IsGlobal": false,
                    "_parameters": {},
                });
                let g = self.insert(ctx, PARAMETER_GROUP, name, body, items(b.get("Tags")))?;
                Ok(json!({ "CacheParameterGroup": g }))
            }
            "ModifyCacheParameterGroup" | "ResetCacheParameterGroup" => {
                let rec = self.find(ctx, PARAMETER_GROUP, name)?;
                let mut body = rec.body.clone();
                let mut params = body["_parameters"].as_object().cloned().unwrap_or_default();
                let given = items(b.get("ParameterNameValues"));
                if op == "ResetCacheParameterGroup"
                    && (bool_of(b, "ResetAllParameters") == Some(true) || given.is_empty())
                {
                    params.clear();
                }
                for p in given {
                    let k = str_of(&p, "ParameterName").to_string();
                    if op == "ModifyCacheParameterGroup" {
                        params.insert(k, p.get("ParameterValue").cloned().unwrap_or(json!("")));
                    } else {
                        params.remove(&k);
                    }
                }
                body["_parameters"] = Value::Object(params);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "CacheParameterGroupName": name }))
            }
            "DescribeCacheParameters" => {
                let rec = self.find(ctx, PARAMETER_GROUP, name)?;
                let source = str_of(b, "Source");
                let overrides = rec.body["_parameters"]
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                let family = str_of(&rec.body, "CacheParameterGroupFamily");
                let mut params: Vec<Value> = Vec::new();
                for (k, default, data_type, change_type, min_version) in default_parameters(family)
                {
                    let user = overrides.get(*k);
                    params.push(json!({
                        "ParameterName": k, "ParameterValue": user.cloned().unwrap_or(json!(default)),
                        "Source": if user.is_some() { "user" } else { "system" },
                        "DataType": data_type, "IsModifiable": true, "ChangeType": change_type,
                        "MinimumEngineVersion": min_version,
                    }));
                }
                for (k, v) in &overrides {
                    if !params.iter().any(|p| p["ParameterName"] == k.as_str()) {
                        params.push(json!({
                            "ParameterName": k, "ParameterValue": v, "Source": "user", "DataType": "string",
                            "IsModifiable": true, "ChangeType": "immediate", "MinimumEngineVersion": "2.6.13",
                        }));
                    }
                }
                params.retain(|p| source.is_empty() || p["Source"] == source);
                Ok(json!({ "Parameters": params, "CacheNodeTypeSpecificParameters": [] }))
            }
            "DeleteCacheParameterGroup" => {
                self.remove(ctx, PARAMETER_GROUP, name)?;
                Ok(json!({}))
            }
            _ => self.describe(ctx, PARAMETER_GROUP, Some(name), "CacheParameterGroups"),
        }
    }

    /// Settings shared by a replication group and its member clusters.
    fn cluster_body(
        &self,
        ctx: &RequestContext,
        id: &str,
        b: &Value,
        group: Option<&str>,
        az_index: usize,
    ) -> Value {
        let (_, region) = account_region(ctx);
        let engine = b.get("Engine").and_then(Value::as_str).unwrap_or("redis");
        let (version, family, default_port) =
            engine_defaults(engine, b.get("EngineVersion").and_then(Value::as_str));
        let port = int_of(b, "Port").unwrap_or(i64::from(default_port));
        let nodes = if group.is_some() {
            1
        } else {
            int_of(b, "NumCacheNodes").unwrap_or(1).max(1)
        };
        let zones = strings(b.get("PreferredAvailabilityZones"));
        let az = zones
            .get(az_index)
            .cloned()
            .or_else(|| {
                b.get("PreferredAvailabilityZone")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("{region}{}", ["a", "b", "c"][az_index % 3]));
        let pg = b
            .get("CacheParameterGroupName")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("default.{family}"));
        let suffix = self.host.ids.alnum(6).to_ascii_lowercase();
        let cache_nodes: Vec<Value> = (1..=nodes)
            .map(|n| {
                json!({
                    "CacheNodeId": format!("{n:04}"), "CacheNodeStatus": "available", "CacheNodeCreateTime": self.now(),
                    "Endpoint": {"Address": format!("{id}.{suffix}.{n:04}.{region}.cache.amazonaws.com"), "Port": port},
                    "ParameterGroupStatus": "in-sync",
                    "CustomerAvailabilityZone": zones.get(n as usize - 1).cloned().unwrap_or_else(|| az.clone()),
                })
            })
            .collect();
        let mut c = json!({
            "CacheClusterId": id,
            "CacheClusterStatus": "available",
            "Engine": engine,
            "EngineVersion": version,
            "CacheNodeType": b.get("CacheNodeType").cloned().unwrap_or(json!("cache.t3.micro")),
            "NumCacheNodes": nodes,
            "PreferredAvailabilityZone": az,
            "CacheClusterCreateTime": self.now(),
            "PreferredMaintenanceWindow": b.get("PreferredMaintenanceWindow").cloned().unwrap_or(json!("sun:05:00-sun:06:00")),
            "CacheSecurityGroups": [],
            "CacheParameterGroup": {"CacheParameterGroupName": pg, "ParameterApplyStatus": "in-sync", "CacheNodeIdsToReboot": []},
            "CacheSubnetGroupName": b.get("CacheSubnetGroupName").cloned().unwrap_or(json!("default")),
            "CacheNodes": cache_nodes,
            "AutoMinorVersionUpgrade": bool_of(b, "AutoMinorVersionUpgrade").unwrap_or(true),
            "SecurityGroups": strings(b.get("SecurityGroupIds")).iter().map(|s| json!({"SecurityGroupId": s, "Status": "active"})).collect::<Vec<_>>(),
            "SnapshotRetentionLimit": int_of(b, "SnapshotRetentionLimit").unwrap_or(0),
            "SnapshotWindow": b.get("SnapshotWindow").cloned().unwrap_or(json!("03:00-04:00")),
            "AuthTokenEnabled": b.get("AuthToken").is_some(),
            "TransitEncryptionEnabled": bool_of(b, "TransitEncryptionEnabled").unwrap_or(false),
            "AtRestEncryptionEnabled": bool_of(b, "AtRestEncryptionEnabled").unwrap_or(false),
            "NetworkType": b.get("NetworkType").cloned().unwrap_or(json!("ipv4")),
            "IpDiscovery": b.get("IpDiscovery").cloned().unwrap_or(json!("ipv4")),
            "LogDeliveryConfigurations": [],
            "ClientDownloadLandingPage": "https://console.aws.amazon.com/elasticache/home#client-download:",
        });
        if let Some(g) = group {
            c["ReplicationGroupId"] = json!(g);
        } else if str_of(b, "AZMode") == "cross-az" {
            c["PreferredAvailabilityZone"] = json!("Multiple");
        }
        if engine == "memcached" {
            c["ConfigurationEndpoint"] = json!({"Address": format!("{id}.{suffix}.cfg.{region}.cache.amazonaws.com"), "Port": port});
        }
        copy(
            &mut c,
            b,
            &["NotificationTopicArn", "TransitEncryptionMode"],
        );
        c
    }

    fn cluster(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let id = str_of(b, "CacheClusterId");
        match op {
            "CreateCacheCluster" => {
                let _guard = self.lock_membership();
                let body = match b.get("ReplicationGroupId").and_then(Value::as_str) {
                    Some(g) => {
                        let rg = self.find(ctx, REPLICATION_GROUP, g)?;
                        let n = items(rg.body.get("MemberClusters")).len();
                        let mut base = rg.body["_settings"].clone();
                        copy(
                            &mut base,
                            b,
                            &["PreferredAvailabilityZone", "CacheNodeType"],
                        );
                        let c = self.cluster_body(ctx, id, &base, Some(g), n);
                        self.add_member(ctx, rg, id)?;
                        c
                    }
                    None => self.cluster_body(ctx, id, b, None, 0),
                };
                let c = self.insert(ctx, CLUSTER, id, body, items(b.get("Tags")))?;
                Ok(json!({ "CacheCluster": c }))
            }
            "ModifyCacheCluster" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, CLUSTER, id)?;
                let mut body = rec.body.clone();
                self.modify_common(&mut body, b);
                if let Some(n) = int_of(b, "NumCacheNodes") {
                    let mut nodes = items(body.get("CacheNodes"));
                    let template = nodes.first().cloned().unwrap_or(json!({}));
                    nodes.truncate(n.max(1) as usize);
                    while (nodes.len() as i64) < n {
                        let mut node = template.clone();
                        node["CacheNodeId"] = json!(format!("{:04}", nodes.len() + 1));
                        nodes.push(node);
                    }
                    body["NumCacheNodes"] = json!(n);
                    body["CacheNodes"] = json!(nodes);
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "CacheCluster": public(rec.body) }))
            }
            "DeleteCacheCluster" => {
                let _guard = self.lock_membership();
                let mut c = self.remove(ctx, CLUSTER, id)?;
                if let Some(g) = c.get("ReplicationGroupId").and_then(Value::as_str) {
                    if let Ok(rg) = self.find(ctx, REPLICATION_GROUP, g) {
                        self.remove_member(ctx, rg, id)?;
                    }
                }
                c["CacheClusterStatus"] = json!("deleting");
                Ok(json!({ "CacheCluster": c }))
            }
            _ => {
                let mut out = self.describe(ctx, CLUSTER, Some(id), "CacheClusters")?;
                if bool_of(b, "ShowCacheNodeInfo") != Some(true) {
                    for c in out["CacheClusters"].as_array_mut().into_iter().flatten() {
                        if let Some(o) = c.as_object_mut() {
                            o.remove("CacheNodes");
                        }
                    }
                }
                Ok(out)
            }
        }
    }

    fn modify_common(&self, body: &mut Value, b: &Value) {
        copy(
            body,
            b,
            &[
                "EngineVersion",
                "CacheNodeType",
                "PreferredMaintenanceWindow",
                "SnapshotWindow",
                "NotificationTopicArn",
                "IpDiscovery",
                "TransitEncryptionMode",
            ],
        );
        if let Some(v) = int_of(b, "SnapshotRetentionLimit") {
            body["SnapshotRetentionLimit"] = json!(v);
        }
        if let Some(v) = bool_of(b, "AutoMinorVersionUpgrade") {
            body["AutoMinorVersionUpgrade"] = json!(v);
        }
        if let Some(v) = bool_of(b, "TransitEncryptionEnabled") {
            body["TransitEncryptionEnabled"] = json!(v);
        }
        if let Some(pg) = b.get("CacheParameterGroupName").filter(|v| !v.is_null()) {
            body["CacheParameterGroup"]["CacheParameterGroupName"] = pg.clone();
        }
        let sgs = strings(b.get("SecurityGroupIds"));
        if !sgs.is_empty() {
            body["SecurityGroups"] = json!(sgs
                .iter()
                .map(|s| json!({"SecurityGroupId": s, "Status": "active"}))
                .collect::<Vec<_>>());
        }
    }

    fn rebuild_groups(&self, ctx: &RequestContext, rg: &mut Value) {
        let members = strings(rg.get("MemberClusters"));
        let port = rg["_settings"].get("Port").cloned().unwrap_or(json!(6379));
        let id = str_of(rg, "ReplicationGroupId").to_string();
        let (_, region) = account_region(ctx);
        let suffix = str_of(rg, "_suffix").to_string();
        let cluster_mode = rg["ClusterEnabled"] == true;
        if cluster_mode {
            let shards = int_of(rg, "_shards").unwrap_or(1).max(1) as usize;
            let per = members.len().div_ceil(shards).max(1);
            let groups: Vec<Value> = members
                .chunks(per)
                .enumerate()
                .map(|(i, chunk)| {
                    json!({
                        "NodeGroupId": format!("{:04}", i + 1), "Status": "available",
                        "Slots": if shards == 1 { "0-16383".to_string() } else { format!("{}-{}", i * 16384 / shards, (i + 1) * 16384 / shards - 1) },
                        "NodeGroupMembers": chunk.iter().map(|c| json!({"CacheClusterId": c, "CacheNodeId": "0001", "PreferredAvailabilityZone": format!("{region}a")})).collect::<Vec<_>>(),
                    })
                })
                .collect();
            rg["NodeGroups"] = json!(groups);
            rg["ConfigurationEndpoint"] = json!({"Address": format!("clustercfg.{id}.{suffix}.{region}.cache.amazonaws.com"), "Port": port});
        } else {
            let members_json: Vec<Value> = members
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    json!({
                        "CacheClusterId": c, "CacheNodeId": "0001", "PreferredAvailabilityZone": format!("{region}{}", ["a", "b", "c"][i % 3]),
                        "CurrentRole": if i == 0 { "primary" } else { "replica" },
                        "ReadEndpoint": {"Address": format!("{c}.{id}.{suffix}.{region}.cache.amazonaws.com"), "Port": port},
                    })
                })
                .collect();
            rg["NodeGroups"] = json!([{
                "NodeGroupId": "0001", "Status": "available",
                "PrimaryEndpoint": {"Address": format!("master.{id}.{suffix}.{region}.cache.amazonaws.com"), "Port": port},
                "ReaderEndpoint": {"Address": format!("replica.{id}.{suffix}.{region}.cache.amazonaws.com"), "Port": port},
                "NodeGroupMembers": members_json,
            }]);
        }
    }

    fn add_member(&self, ctx: &RequestContext, rg: CrudRecord, id: &str) -> Result<(), CloudError> {
        let mut body = rg.body.clone();
        let mut members = items(body.get("MemberClusters"));
        members.push(json!(id));
        body["MemberClusters"] = json!(members);
        self.rebuild_groups(ctx, &mut body);
        self.engine.replace(&ctx.sandbox, rg, body)?;
        Ok(())
    }

    fn remove_member(
        &self,
        ctx: &RequestContext,
        rg: CrudRecord,
        id: &str,
    ) -> Result<(), CloudError> {
        let mut body = rg.body.clone();
        let mut members = items(body.get("MemberClusters"));
        members.retain(|m| m != id);
        body["MemberClusters"] = json!(members);
        self.rebuild_groups(ctx, &mut body);
        self.engine.replace(&ctx.sandbox, rg, body)?;
        Ok(())
    }

    fn replication_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let id = str_of(b, "ReplicationGroupId");
        match op {
            "CreateReplicationGroup" => {
                let _guard = self.lock_membership();
                if self
                    .engine
                    .get(&ctx.sandbox, REPLICATION_GROUP.ty, &Self::key(ctx, id))
                    .is_some()
                {
                    return Err(fault(
                        REPLICATION_GROUP.exists,
                        400,
                        format!("Replication group {id} already exists."),
                    ));
                }
                let engine = b.get("Engine").and_then(Value::as_str).unwrap_or("redis");
                let (version, _, port) =
                    engine_defaults(engine, b.get("EngineVersion").and_then(Value::as_str));
                let shards = int_of(b, "NumNodeGroups");
                let cluster_mode = shards.is_some_and(|n| n > 1)
                    || str_of(b, "ClusterMode") == "enabled"
                    || str_of(b, "CacheParameterGroupName").contains("cluster.on");
                let names: Vec<String> = if cluster_mode {
                    let replicas = int_of(b, "ReplicasPerNodeGroup").unwrap_or(1);
                    (1..=shards.unwrap_or(1))
                        .flat_map(|s| {
                            (1..=replicas + 1).map(move |n| format!("{id}-{s:04}-{n:03}"))
                        })
                        .collect()
                } else {
                    let n = int_of(b, "NumCacheClusters")
                        .or_else(|| int_of(b, "ReplicasPerNodeGroup").map(|r| r + 1))
                        .unwrap_or(1);
                    (1..=n).map(|n| format!("{id}-{n:03}")).collect()
                };
                let mut settings = b.clone();
                settings["Engine"] = json!(engine);
                settings["EngineVersion"] = json!(version);
                settings["Port"] = json!(int_of(b, "Port").unwrap_or(i64::from(port)));
                for (i, n) in names.iter().enumerate() {
                    let c = self.cluster_body(ctx, n, &settings, Some(id), i);
                    self.insert(ctx, CLUSTER, n, c, vec![])?;
                }
                let failover = bool_of(b, "AutomaticFailoverEnabled").unwrap_or(cluster_mode);
                let mut body = json!({
                    "ReplicationGroupId": id,
                    "Description": b.get("ReplicationGroupDescription").cloned().unwrap_or(json!(" ")),
                    "GlobalReplicationGroupInfo": {},
                    "Status": "available",
                    "PendingModifiedValues": {},
                    "MemberClusters": names,
                    "AutomaticFailover": if failover { "enabled" } else { "disabled" },
                    "MultiAZ": if bool_of(b, "MultiAZEnabled") == Some(true) { "enabled" } else { "disabled" },
                    "SnapshotRetentionLimit": int_of(b, "SnapshotRetentionLimit").unwrap_or(0),
                    "SnapshotWindow": b.get("SnapshotWindow").cloned().unwrap_or(json!("03:00-04:00")),
                    "ClusterEnabled": cluster_mode,
                    "ClusterMode": if cluster_mode { "enabled" } else { "disabled" },
                    "CacheNodeType": b.get("CacheNodeType").cloned().unwrap_or(json!("cache.t3.micro")),
                    "AuthTokenEnabled": b.get("AuthToken").is_some(),
                    "TransitEncryptionEnabled": bool_of(b, "TransitEncryptionEnabled").unwrap_or(false),
                    "AtRestEncryptionEnabled": bool_of(b, "AtRestEncryptionEnabled").unwrap_or(false),
                    "MemberClustersOutpostArns": [],
                    "LogDeliveryConfigurations": items(b.get("LogDeliveryConfigurations")).iter().map(|l| { let mut l = l.clone(); l["Status"] = json!("active"); l }).collect::<Vec<_>>(),
                    "ReplicationGroupCreateTime": self.now(),
                    "DataTiering": if bool_of(b, "DataTieringEnabled") == Some(true) { "enabled" } else { "disabled" },
                    "AutoMinorVersionUpgrade": bool_of(b, "AutoMinorVersionUpgrade").unwrap_or(true),
                    "NetworkType": b.get("NetworkType").cloned().unwrap_or(json!("ipv4")),
                    "IpDiscovery": b.get("IpDiscovery").cloned().unwrap_or(json!("ipv4")),
                    "Engine": engine,
                    "_settings": settings,
                    "_shards": shards.unwrap_or(1),
                    "_suffix": self.host.ids.alnum(6).to_ascii_lowercase(),
                });
                copy(
                    &mut body,
                    b,
                    &[
                        "KmsKeyId",
                        "SnapshottingClusterId",
                        "TransitEncryptionMode",
                        "UserGroupIds",
                    ],
                );
                self.rebuild_groups(ctx, &mut body);
                let g = self.insert(ctx, REPLICATION_GROUP, id, body, items(b.get("Tags")))?;
                Ok(json!({ "ReplicationGroup": g }))
            }
            "ModifyReplicationGroup" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, REPLICATION_GROUP, id)?;
                let mut body = rec.body.clone();
                if let Some(d) = b.get("ReplicationGroupDescription") {
                    body["Description"] = d.clone();
                }
                copy(
                    &mut body,
                    b,
                    &[
                        "CacheNodeType",
                        "SnapshotWindow",
                        "IpDiscovery",
                        "TransitEncryptionMode",
                        "Engine",
                    ],
                );
                if let Some(v) = int_of(b, "SnapshotRetentionLimit") {
                    body["SnapshotRetentionLimit"] = json!(v);
                }
                for (flag, field) in [
                    ("AutomaticFailoverEnabled", "AutomaticFailover"),
                    ("MultiAZEnabled", "MultiAZ"),
                ] {
                    if let Some(v) = bool_of(b, flag) {
                        body[field] = json!(if v { "enabled" } else { "disabled" });
                    }
                }
                for k in ["AutoMinorVersionUpgrade", "TransitEncryptionEnabled"] {
                    if let Some(v) = bool_of(b, k) {
                        body[k] = json!(v);
                    }
                }
                if str_of(b, "AuthTokenUpdateStrategy") == "DELETE" {
                    body["AuthTokenEnabled"] = json!(false);
                } else if b.get("AuthToken").is_some() {
                    body["AuthTokenEnabled"] = json!(true);
                }
                let logs = items(b.get("LogDeliveryConfigurations"));
                if !logs.is_empty() {
                    body["LogDeliveryConfigurations"] = json!(logs
                        .iter()
                        .filter(|l| bool_of(l, "Enabled") != Some(false))
                        .map(|l| {
                            let mut l = l.clone();
                            if let Some(o) = l.as_object_mut() {
                                o.remove("Enabled");
                            }
                            l["Status"] = json!("active");
                            l
                        })
                        .collect::<Vec<_>>());
                }
                let add = strings(b.get("UserGroupIdsToAdd"));
                let remove = strings(b.get("UserGroupIdsToRemove"));
                if !add.is_empty() || !remove.is_empty() {
                    let mut groups = strings(body.get("UserGroupIds"));
                    groups.retain(|g| !remove.iter().any(|r| r.eq_ignore_ascii_case(g)));
                    for g in add {
                        let g = str_of(&self.find(ctx, USER_GROUP, &g)?.body, "UserGroupId")
                            .to_string();
                        if !groups.iter().any(|x| x.eq_ignore_ascii_case(&g)) {
                            groups.push(g);
                        }
                    }
                    body["UserGroupIds"] = json!(groups);
                }
                if let Some(s) = body["_settings"].as_object_mut() {
                    for (k, v) in b.as_object().into_iter().flatten() {
                        s.insert(k.clone(), v.clone());
                    }
                }
                for m in strings(body.get("MemberClusters")) {
                    if let Ok(c) = self.find(ctx, CLUSTER, &m) {
                        let mut cb = c.body.clone();
                        self.modify_common(&mut cb, b);
                        self.engine.replace(&ctx.sandbox, c, cb)?;
                    }
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "ReplicationGroup": public(rec.body) }))
            }
            "IncreaseReplicaCount" | "DecreaseReplicaCount" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, REPLICATION_GROUP, id)?;
                let target = int_of(b, "NewReplicaCount").unwrap_or(0) + 1;
                let mut members = strings(rec.body.get("MemberClusters"));
                let settings = rec.body["_settings"].clone();
                while (members.len() as i64) > target.max(1) {
                    if let Some(m) = members.pop() {
                        if let Ok(c) = self.find(ctx, CLUSTER, &m) {
                            self.engine.delete(&ctx.sandbox, CLUSTER.ty, &c.id);
                        }
                    }
                }
                let mut n = members.len();
                while (members.len() as i64) < target {
                    n += 1;
                    let name = format!("{id}-{n:03}");
                    if self
                        .engine
                        .get(&ctx.sandbox, CLUSTER.ty, &Self::key(ctx, &name))
                        .is_some()
                    {
                        continue;
                    }
                    let c = self.cluster_body(ctx, &name, &settings, Some(id), members.len());
                    self.insert(ctx, CLUSTER, &name, c, vec![])?;
                    members.push(name);
                }
                let mut body = rec.body.clone();
                body["MemberClusters"] = json!(members);
                self.rebuild_groups(ctx, &mut body);
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "ReplicationGroup": public(rec.body) }))
            }
            "DeleteReplicationGroup" => {
                let _guard = self.lock_membership();
                let mut g = self.remove(ctx, REPLICATION_GROUP, id)?;
                for m in strings(g.get("MemberClusters")) {
                    if let Ok(c) = self.find(ctx, CLUSTER, &m) {
                        self.engine.delete(&ctx.sandbox, CLUSTER.ty, &c.id);
                    }
                }
                g["Status"] = json!("deleting");
                Ok(json!({ "ReplicationGroup": g }))
            }
            "DescribeReplicationGroups" => {
                self.describe(ctx, REPLICATION_GROUP, Some(id), "ReplicationGroups")
            }
            other => Err(CloudError::not_implemented("elasticache", other)),
        }
    }

    fn serverless(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "ServerlessCacheName");
        match op {
            "CreateServerlessCache" => {
                let (_, region) = account_region(ctx);
                let engine = str_of(b, "Engine");
                let major = b
                    .get("MajorEngineVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(if engine == "memcached" {
                        "1.6"
                    } else if engine == "valkey" {
                        "8"
                    } else {
                        "7"
                    })
                    .to_string();
                let port = if engine == "memcached" { 11211 } else { 6379 };
                let suffix = self.host.ids.alnum(6).to_ascii_lowercase();
                let host = format!("{name}-{suffix}.serverless.{region}.cache.amazonaws.com");
                let mut body = json!({
                    "ServerlessCacheName": name,
                    "Description": b.get("Description").cloned().unwrap_or(json!("")),
                    "CreateTime": self.now(),
                    "Status": "available",
                    "Engine": engine,
                    "MajorEngineVersion": major,
                    "FullEngineVersion": if engine == "memcached" { format!("{major}.21") } else { format!("{major}.0") },
                    "SecurityGroupIds": strings(b.get("SecurityGroupIds")),
                    "SubnetIds": strings(b.get("SubnetIds")),
                    "Endpoint": {"Address": host, "Port": port},
                    "ReaderEndpoint": {"Address": host, "Port": port + 1},
                    "SnapshotRetentionLimit": int_of(b, "SnapshotRetentionLimit").unwrap_or(0),
                    "DailySnapshotTime": b.get("DailySnapshotTime").cloned().unwrap_or(json!("04:00")),
                });
                copy(
                    &mut body,
                    b,
                    &["CacheUsageLimits", "KmsKeyId", "UserGroupId"],
                );
                let c = self.insert(ctx, SERVERLESS, name, body, items(b.get("Tags")))?;
                Ok(json!({ "ServerlessCache": c }))
            }
            "ModifyServerlessCache" => {
                let rec = self.find(ctx, SERVERLESS, name)?;
                let mut body = rec.body.clone();
                copy(
                    &mut body,
                    b,
                    &[
                        "Description",
                        "CacheUsageLimits",
                        "DailySnapshotTime",
                        "UserGroupId",
                        "Engine",
                        "MajorEngineVersion",
                    ],
                );
                if bool_of(b, "RemoveUserGroup") == Some(true) {
                    if let Some(o) = body.as_object_mut() {
                        o.remove("UserGroupId");
                    }
                }
                if let Some(v) = int_of(b, "SnapshotRetentionLimit") {
                    body["SnapshotRetentionLimit"] = json!(v);
                }
                let sgs = strings(b.get("SecurityGroupIds"));
                if !sgs.is_empty() {
                    body["SecurityGroupIds"] = json!(sgs);
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "ServerlessCache": public(rec.body) }))
            }
            "DeleteServerlessCache" => {
                let mut c = self.remove(ctx, SERVERLESS, name)?;
                c["Status"] = json!("deleting");
                Ok(json!({ "ServerlessCache": c }))
            }
            _ => self.describe(ctx, SERVERLESS, Some(name), "ServerlessCaches"),
        }
    }

    fn authentication(b: &Value) -> Value {
        let mode = &b["AuthenticationMode"];
        let passwords = strings(b.get("Passwords")).len();
        let ty = match mode["Type"].as_str() {
            Some("iam") => "iam",
            Some("no-password-required") => "no-password",
            Some(_) => "password",
            None if bool_of(b, "NoPasswordRequired") == Some(true) => "no-password",
            None => "password",
        };
        let count = if ty == "password" {
            passwords.max(strings(mode.get("Passwords")).len())
        } else {
            0
        };
        json!({"Type": ty, "PasswordCount": count})
    }

    fn user(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let id = str_of(b, "UserId");
        match op {
            "CreateUser" => {
                let body = json!({
                    "UserId": id,
                    "UserName": b["UserName"],
                    "Status": "active",
                    "Engine": b["Engine"],
                    "MinimumEngineVersion": "6.0",
                    "AccessString": b["AccessString"],
                    "UserGroupIds": [],
                    "Authentication": Self::authentication(b),
                });
                self.insert(ctx, USER, id, body, items(b.get("Tags")))
            }
            "ModifyUser" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, USER, id)?;
                let mut body = rec.body.clone();
                copy(&mut body, b, &["AccessString", "Engine"]);
                if b.get("Passwords").is_some()
                    || b.get("AuthenticationMode").is_some()
                    || b.get("NoPasswordRequired").is_some()
                {
                    body["Authentication"] = Self::authentication(b);
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(public(rec.body))
            }
            "DeleteUser" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, USER, id)?;
                let user = str_of(&rec.body, "UserId").to_string();
                for g in strings(rec.body.get("UserGroupIds")) {
                    if let Ok(group) = self.find(ctx, USER_GROUP, &g) {
                        let mut body = group.body.clone();
                        let mut users = strings(body.get("UserIds"));
                        users.retain(|u| !u.eq_ignore_ascii_case(&user));
                        body["UserIds"] = json!(users);
                        self.engine.replace(&ctx.sandbox, group, body)?;
                    }
                }
                let mut body = self.remove(ctx, USER, id)?;
                body["Status"] = json!("deleting");
                Ok(body)
            }
            _ => {
                let mut users = if id.is_empty() {
                    let mut users: Vec<_> = self
                        .all(ctx, USER)
                        .into_iter()
                        .map(|r| public(r.body))
                        .collect();
                    if !users
                        .iter()
                        .any(|u| str_of(u, "UserId").eq_ignore_ascii_case(DEFAULT_USER))
                    {
                        users.insert(0, self.default_user(ctx));
                    }
                    users
                } else {
                    vec![match self.find(ctx, USER, id) {
                        Ok(rec) => public(rec.body),
                        Err(_) if id.eq_ignore_ascii_case(DEFAULT_USER) => self.default_user(ctx),
                        Err(e) => return Err(e),
                    }]
                };
                if let Some(engine) = b.get("Engine").and_then(Value::as_str) {
                    users.retain(|u| u["Engine"] == engine);
                }
                Ok(json!({"Users": users}))
            }
        }
    }

    fn default_user(&self, ctx: &RequestContext) -> Value {
        json!({
            "UserId": DEFAULT_USER,
            "UserName": DEFAULT_USER,
            "Status": "active",
            "Engine": "redis",
            "MinimumEngineVersion": "6.0",
            "AccessString": "on ~* +@all",
            "UserGroupIds": [],
            "Authentication": {"Type": "no-password"},
            "ARN": Self::arn(ctx, USER, DEFAULT_USER),
        })
    }

    fn lock_membership(&self) -> std::sync::MutexGuard<'_, ()> {
        self.membership
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Canonical user IDs as stored, failing on an unknown user.
    fn user_ids(&self, ctx: &RequestContext, ids: &[String]) -> Result<Vec<String>, CloudError> {
        let mut out: Vec<String> = Vec::new();
        for u in ids {
            let id = match self.find(ctx, USER, u) {
                Ok(rec) => str_of(&rec.body, "UserId").to_string(),
                Err(_) if u.eq_ignore_ascii_case(DEFAULT_USER) => DEFAULT_USER.to_string(),
                Err(e) => return Err(e),
            };
            if !out.iter().any(|o| o.eq_ignore_ascii_case(&id)) {
                out.push(id);
            }
        }
        Ok(out)
    }

    fn set_user_groups(&self, ctx: &RequestContext, users: &[String], group: &str, member: bool) {
        for u in users {
            if let Ok(rec) = self.find(ctx, USER, u) {
                let mut body = rec.body.clone();
                let mut groups = strings(body.get("UserGroupIds"));
                groups.retain(|g| !g.eq_ignore_ascii_case(group));
                if member {
                    groups.push(group.to_string());
                }
                body["UserGroupIds"] = json!(groups);
                let _ = self.engine.replace(&ctx.sandbox, rec, body);
            }
        }
    }

    fn user_group(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let id = str_of(b, "UserGroupId");
        match op {
            "CreateUserGroup" => {
                let _guard = self.lock_membership();
                let users = self.user_ids(ctx, &strings(b.get("UserIds")))?;
                let body = json!({
                    "UserGroupId": id,
                    "Status": "active",
                    "Engine": b["Engine"],
                    "UserIds": users,
                    "MinimumEngineVersion": "6.0",
                    "ReplicationGroups": [],
                    "ServerlessCaches": [],
                });
                let out = self.insert(ctx, USER_GROUP, id, body, items(b.get("Tags")))?;
                self.set_user_groups(ctx, &users, id, true);
                Ok(out)
            }
            "ModifyUserGroup" => {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, USER_GROUP, id)?;
                let group = str_of(&rec.body, "UserGroupId").to_string();
                let mut body = rec.body.clone();
                let mut users = strings(body.get("UserIds"));
                let add = self.user_ids(ctx, &strings(b.get("UserIdsToAdd")))?;
                let remove = strings(b.get("UserIdsToRemove"));
                for u in &add {
                    if !users.iter().any(|x| x.eq_ignore_ascii_case(u)) {
                        users.push(u.clone());
                    }
                }
                users.retain(|u| !remove.iter().any(|x| x.eq_ignore_ascii_case(u)));
                body["UserIds"] = json!(users);
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                self.set_user_groups(ctx, &add, &group, true);
                self.set_user_groups(ctx, &remove, &group, false);
                Ok(public(rec.body))
            }
            "DeleteUserGroup" => {
                let _guard = self.lock_membership();
                let group =
                    str_of(&self.find(ctx, USER_GROUP, id)?.body, "UserGroupId").to_string();
                let in_use = self
                    .engine
                    .list(&ctx.sandbox, REPLICATION_GROUP.ty, &parent(ctx))
                    .iter()
                    .any(|r| {
                        strings(r.body.get("UserGroupIds"))
                            .iter()
                            .any(|g| g.eq_ignore_ascii_case(&group))
                    })
                    || self
                        .engine
                        .list(&ctx.sandbox, SERVERLESS.ty, &parent(ctx))
                        .iter()
                        .any(|r| str_of(&r.body, "UserGroupId").eq_ignore_ascii_case(&group));
                if in_use {
                    return Err(fault(
                        "InvalidUserGroupState",
                        400,
                        format!("User group {group} is associated with a cache."),
                    ));
                }
                let mut body = self.remove(ctx, USER_GROUP, id)?;
                self.set_user_groups(ctx, &strings(body.get("UserIds")), &group, false);
                body["Status"] = json!("deleting");
                Ok(body)
            }
            _ => self.describe(ctx, USER_GROUP, Some(id), "UserGroups"),
        }
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Result<(Kind, CrudRecord), CloudError> {
        KINDS
            .iter()
            .find_map(|k| {
                self.all(ctx, *k)
                    .into_iter()
                    .find(|r| r.body["ARN"] == arn)
                    .map(|r| (*k, r))
            })
            .ok_or_else(|| {
                let kind = if arn.contains(":cluster:") {
                    "CacheClusterNotFound"
                } else {
                    "InvalidARN"
                };
                fault(kind, 404, format!("The resource {arn} could not be found."))
            })
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock_membership();
        let (_, rec) = self.by_arn(ctx, str_of(b, "ResourceName"))?;
        let mut tags = items(rec.body.get("_tags"));
        if op != "ListTagsForResource" {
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
            body["_tags"] = json!(tags);
            self.engine.replace(&ctx.sandbox, rec, body)?;
        }
        Ok(json!({ "TagList": tags }))
    }

    fn engine_versions(b: &Value) -> Value {
        let engines: Vec<&str> = match b.get("Engine").and_then(Value::as_str) {
            Some(e) => vec![e],
            None => vec!["redis", "valkey", "memcached"],
        };
        let mut out = Vec::new();
        for e in engines {
            let versions: &[&str] = match e {
                "memcached" => &["1.6.17", "1.6.22"],
                "valkey" => &["7.2", "8.0"],
                _ => &["6.2.6", "7.0.7", "7.1.0"],
            };
            for v in versions {
                if b.get("EngineVersion")
                    .and_then(Value::as_str)
                    .is_some_and(|w| !v.starts_with(w.trim_end_matches(".x")))
                {
                    continue;
                }
                let (_, family, _) = engine_defaults(e, Some(v));
                out.push(json!({"Engine": e, "EngineVersion": v, "CacheParameterGroupFamily": family, "CacheEngineDescription": e, "CacheEngineVersionDescription": format!("{e} {v}")}));
            }
        }
        json!({ "CacheEngineVersions": out })
    }

    fn handle(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        if op.contains("CacheSubnetGroup") {
            return self.subnet_group(ctx, op, b);
        }
        if op.contains("CacheParameterGroup") || op == "DescribeCacheParameters" {
            return self.parameter_group(ctx, op, b);
        }
        if op.contains("CacheCluster") {
            return self.cluster(ctx, op, b);
        }
        if op.contains("ReplicationGroup") || op.ends_with("ReplicaCount") {
            return self.replication_group(ctx, op, b);
        }
        if op.contains("ServerlessCache") {
            return self.serverless(ctx, op, b);
        }
        if op.ends_with("UserGroup") || op == "DescribeUserGroups" {
            return self.user_group(ctx, op, b);
        }
        if op.ends_with("User") || op == "DescribeUsers" {
            return self.user(ctx, op, b);
        }
        match op {
            "AddTagsToResource" | "RemoveTagsFromResource" | "ListTagsForResource" => {
                self.tags(ctx, op, b)
            }
            "DescribeCacheEngineVersions" => Ok(Self::engine_versions(b)),
            other => Err(CloudError::not_implemented("elasticache", other)),
        }
    }
}

/// The stored body without internal (`_`-prefixed) members.
/// Points every `{Address, Port}` endpoint in `v` at `local`.
fn localize(v: &mut Value, local: &Value) {
    match v {
        Value::Object(o) => {
            if o.get("Address").is_some_and(Value::is_string) && o.contains_key("Port") {
                o.insert("Address".into(), local["Address"].clone());
                o.insert("Port".into(), local["Port"].clone());
            }
            for (k, x) in o.iter_mut() {
                if k != "_local" {
                    localize(x, local);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| localize(x, local)),
        _ => {}
    }
}

impl ElastiCache {
    /// The resource whose data plane an op creates or removes.
    fn server_target(op: &str, b: &Value) -> Option<(Kind, String)> {
        match op {
            "CreateCacheCluster" | "DeleteCacheCluster"
                if b.get("ReplicationGroupId").is_none() =>
            {
                Some((CLUSTER, str_of(b, "CacheClusterId").to_string()))
            }
            "CreateReplicationGroup" | "DeleteReplicationGroup" => Some((
                REPLICATION_GROUP,
                str_of(b, "ReplicationGroupId").to_string(),
            )),
            "CreateServerlessCache" | "DeleteServerlessCache" => {
                Some((SERVERLESS, str_of(b, "ServerlessCacheName").to_string()))
            }
            _ => None,
        }
    }

    fn server_key(ctx: &RequestContext, kind: Kind, id: &str) -> String {
        format!(
            "{}/elasticache/{}/{}",
            ctx.sandbox.0,
            kind.ty,
            Self::key(ctx, id)
        )
    }

    async fn serve(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        // The service's quotas; node and member lists are built from these numbers.
        for (k, max) in [
            ("NumCacheNodes", 40),
            ("NumNodeGroups", 500),
            ("ReplicasPerNodeGroup", 5),
            ("NumCacheClusters", 6),
            ("NewReplicaCount", 5),
        ] {
            if int_of(b, k).is_some_and(|n| n > max) {
                return Err(invalid(format!("{k} must be at most {max}.")));
            }
        }
        let servers = DbServers::of(&self.host);
        let target = Self::server_target(op, b);
        let mut local = None;
        if let (Some((kind, id)), true) = (&target, op.starts_with("Create")) {
            let engine = b.get("Engine").and_then(Value::as_str).unwrap_or("redis");
            let mut spec = Spec::new(if engine == "memcached" {
                Engine::Memcached
            } else {
                Engine::Redis
            })
            .version(
                b.get("EngineVersion")
                    .or_else(|| b.get("MajorEngineVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or(if engine == "valkey" { "8" } else { "7" }),
            );
            if let Some(t) = b.get("AuthToken").and_then(Value::as_str) {
                spec = spec.password(t);
            }
            if servers.active(spec.engine)
                && self
                    .engine
                    .get(&ctx.sandbox, kind.ty, &Self::key(ctx, id))
                    .is_none()
            {
                let key = Self::server_key(ctx, *kind, id);
                if let Some(ep) = servers
                    .ensure(&key, &spec)
                    .await
                    .map_err(CloudError::internal)?
                {
                    local = Some(json!({"Address": ep.host, "Port": ep.port}));
                }
            }
        }
        let result = {
            // One change at a time: a handler reads records, changes them and writes them back.
            let _turn = TURN
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.handle(ctx, op, b)
        };
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                if let (Some((kind, id)), Some(_)) = (&target, &local) {
                    servers.release(&Self::server_key(ctx, *kind, id)).await;
                }
                return Err(e);
            }
        };
        if let Some((kind, id)) = &target {
            if op.starts_with("Delete") {
                servers.release(&Self::server_key(ctx, *kind, id)).await;
            } else if let Some(l) = &local {
                let _guard = self.lock_membership();
                let rec = self.find(ctx, *kind, id)?;
                let mut body = rec.body.clone();
                body["_local"] = l.clone();
                self.engine.replace(&ctx.sandbox, rec, body)?;
            }
        }
        self.localize_all(ctx)?;
        let mut value = value;
        let local = local.or_else(|| {
            [
                (REPLICATION_GROUP, "ReplicationGroupId"),
                (SERVERLESS, "ServerlessCacheName"),
                (CLUSTER, "CacheClusterId"),
            ]
            .into_iter()
            .find_map(|(k, f)| {
                let id = b.get(f).and_then(Value::as_str)?;
                self.find(ctx, k, id).ok()?.body.get("_local").cloned()
            })
        });
        if let Some(l) = &local {
            localize(&mut value, l);
        }
        Ok(value)
    }

    /// Rewrites stored endpoints of resources with a local server, member clusters included.
    fn localize_all(&self, ctx: &RequestContext) -> Result<(), CloudError> {
        let _guard = self.lock_membership();
        let mut members: Vec<(String, Value)> = Vec::new();
        for rg in self.all(ctx, REPLICATION_GROUP) {
            if let Some(l) = rg.body.get("_local") {
                for m in strings(rg.body.get("MemberClusters")) {
                    members.push((m, l.clone()));
                }
            }
        }
        for (kind, rec) in [CLUSTER, REPLICATION_GROUP, SERVERLESS]
            .into_iter()
            .flat_map(|k| self.all(ctx, k).into_iter().map(move |r| (k, r)))
        {
            let id = str_of(&rec.body, kind.id_field).to_string();
            let Some(l) = rec.body.get("_local").cloned().or_else(|| {
                members
                    .iter()
                    .find(|(m, _)| *m == id)
                    .map(|(_, l)| l.clone())
            }) else {
                continue;
            };
            let mut body = rec.body.clone();
            body["_local"] = l.clone();
            localize(&mut body, &l);
            if body != rec.body {
                self.engine.replace(&ctx.sandbox, rec, body)?;
            }
        }
        Ok(())
    }
}

fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ElastiCache {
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
