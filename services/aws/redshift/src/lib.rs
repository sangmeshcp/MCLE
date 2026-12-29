#![forbid(unsafe_code)]
//! The Amazon Redshift control plane: clusters, subnet and parameter groups, snapshots and tags.
//! No database listens at a cluster's endpoint.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::{query, xml};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const NS: &str = "http://redshift.amazonaws.com/doc/2012-12-01/";
const CLUSTER: &str = "cluster";
const SUBNETS: &str = "subnetgroup";
const PARAMETERS: &str = "parametergroup";
const SNAPSHOT: &str = "snapshot";
const FAMILIES: [&str; 2] = ["redshift-1.0", "redshift-2.0"];
const NODE_TYPES: [&str; 7] = [
    "dc2.large",
    "dc2.8xlarge",
    "ra3.large",
    "ra3.xlplus",
    "ra3.4xlarge",
    "ra3.16xlarge",
    "rg.xlarge",
];
/// Name, default value, data type and apply type.
const DEFAULTS: [(&str, &str, &str, &str); 14] = [
    ("auto_analyze", "true", "boolean", "static"),
    ("auto_mv", "true", "boolean", "dynamic"),
    ("datestyle", "ISO, MDY", "string", "dynamic"),
    (
        "enable_case_sensitive_identifier",
        "false",
        "boolean",
        "dynamic",
    ),
    ("enable_user_activity_logging", "false", "boolean", "static"),
    ("extra_float_digits", "0", "integer", "dynamic"),
    (
        "max_concurrency_scaling_clusters",
        "1",
        "integer",
        "dynamic",
    ),
    ("max_cursor_result_set_size", "default", "integer", "static"),
    ("query_group", "default", "string", "dynamic"),
    ("require_ssl", "true", "boolean", "static"),
    ("search_path", "$user, public", "string", "dynamic"),
    ("statement_timeout", "0", "integer", "dynamic"),
    ("use_fips_ssl", "false", "boolean", "static"),
    (
        "wlm_json_configuration",
        "[{\"auto_wlm\":true}]",
        "string",
        "static",
    ),
];
/// Request members that are stored on the cluster as they are.
const SETTINGS: [&str; 10] = [
    "NodeType",
    "AutomatedSnapshotRetentionPeriod",
    "ManualSnapshotRetentionPeriod",
    "PreferredMaintenanceWindow",
    "ClusterVersion",
    "AllowVersionUpgrade",
    "PubliclyAccessible",
    "EnhancedVpcRouting",
    "Encrypted",
    "KmsKeyId",
];

fn fault(code: &str, status: u16, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message)
        .with_code(code)
        .with_status(status)
}

fn invalid(message: impl Into<String>) -> CloudError {
    fault("InvalidParameterValue", 400, message)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn required<'a>(v: &'a Value, k: &str) -> Result<&'a str, CloudError> {
    Some(text(v, k))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| fault("MissingParameter", 400, format!("{k} is required.")))
}

/// A list member as the query protocol decodes it: `{item: [..]}` or `{item: one}`.
fn list(v: &Value, k: &str, item: &str) -> Vec<Value> {
    match &v[k][item] {
        Value::Array(a) => a.clone(),
        Value::Null => vec![],
        one => vec![one.clone()],
    }
}

fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn key(ctx: &RequestContext, kind: &str, id: &str) -> String {
    let (account, region) = location(ctx);
    format!("{account}/{region}/{kind}/{id}")
}

fn arn(ctx: &RequestContext, kind: &str, id: &str) -> String {
    let (account, region) = location(ctx);
    format!("arn:aws:redshift:{region}:{account}:{kind}:{id}")
}

/// Identifiers are lower-cased: letters, digits and single hyphens, starting with a letter.
fn identifier(v: &Value, k: &str) -> Result<String, CloudError> {
    let id = required(v, k)?.to_ascii_lowercase();
    let ok = id.len() <= 63
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && !id.ends_with('-')
        && !id.contains("--")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    ok.then_some(id)
        .ok_or_else(|| invalid(format!("{k} is not a valid identifier.")))
}

fn password(p: &str) -> Result<(), CloudError> {
    let ok = (8..=64).contains(&p.len())
        && p.chars().any(|c| c.is_ascii_uppercase())
        && p.chars().any(|c| c.is_ascii_lowercase())
        && p.chars().any(|c| c.is_ascii_digit())
        && !p.contains(['\'', '"', '\\', '/', '@', ' ']);
    ok.then_some(())
        .ok_or_else(|| invalid("The parameter MasterUserPassword is not a valid password."))
}

/// Refuses members this emulator does not act on.
fn only(body: &Value, allowed: &[&str]) -> Result<(), CloudError> {
    // Terraform sends these at their defaults, which is how every cluster here already is.
    let defaults = [
        ("AvailabilityZoneRelocation", "false"),
        ("MultiAZ", "false"),
        ("ManageMasterPassword", "false"),
        ("MaintenanceTrackName", "current"),
    ];
    let extra = body.as_object().into_iter().flatten().find(|(k, v)| {
        !defaults
            .iter()
            .any(|d| d.0 == *k && v.as_str() == Some(d.1))
            && !["Action", "Version"].contains(&k.as_str())
            && !allowed.contains(&k.as_str())
            && !SETTINGS.contains(&k.as_str())
    });
    match extra {
        Some((k, _)) => Err(fault(
            "UnsupportedOperation",
            400,
            format!("MCLE does not implement the parameter {k}."),
        )),
        None => Ok(()),
    }
}

fn tags_of(body: &Value, into: &mut Vec<Value>) -> Result<(), CloudError> {
    for tag in list(body, "Tags", "Tag") {
        let k = text(&tag, "Key").to_string();
        if k.is_empty() || k.starts_with("aws:") {
            return Err(fault("InvalidTagFault", 400, "The tag is not valid."));
        }
        into.retain(|t| text(t, "Key") != k);
        into.push(json!({"Key": k, "Value": text(&tag, "Value")}));
    }
    if into.len() > 50 {
        return Err(fault(
            "TagLimitExceededFault",
            400,
            "A resource can have at most 50 tags.",
        ));
    }
    Ok(())
}

/// Attaches the roles in `member` and sets the default, which must be one of the attached roles.
fn attach_roles(cluster: &mut Value, body: &Value, member: &str) -> Result<(), CloudError> {
    let mut roles = cluster["IamRoles"].as_array().cloned().unwrap_or_default();
    for arn in list(body, member, "IamRoleArn") {
        let valid = arn
            .as_str()
            .and_then(|a| a.strip_prefix("arn:"))
            .is_some_and(|a| a.contains(":iam::") && a.contains(":role/"));
        if !valid {
            return Err(invalid(format!("{arn} is not the ARN of an IAM role.")));
        }
        if !roles.iter().any(|r| r["IamRoleArn"] == arn) {
            roles.push(json!({"IamRoleArn": arn, "ApplyStatus": "in-sync"}));
        }
    }
    if roles.len() > 50 {
        return Err(invalid("A cluster can have at most 50 IAM roles."));
    }
    match text(body, "DefaultIamRoleArn") {
        "" => {}
        default if roles.iter().any(|r| r["IamRoleArn"] == default) => {
            cluster["DefaultIamRoleArn"] = json!(default);
        }
        _ => {
            return Err(invalid(
                "The default IAM role must be associated with the cluster.",
            ))
        }
    }
    cluster["IamRoles"] = Value::Array(roles);
    Ok(())
}

/// Records carry `Tags`; `TagKeys` and `TagValues` select those that have any of them.
fn tagged_like(record: &Value, body: &Value) -> bool {
    let keys = list(body, "TagKeys", "TagKey");
    let values = list(body, "TagValues", "TagValue");
    if keys.is_empty() && values.is_empty() {
        return true;
    }
    record["Tags"].as_array().is_some_and(|tags| {
        tags.iter()
            .any(|t| keys.contains(&t["Key"]) || values.contains(&t["Value"]))
    })
}

fn page(all: Vec<Value>, name: &str, body: &Value) -> Result<Value, CloudError> {
    let start: usize = match text(body, "Marker") {
        "" => 0,
        m => m.parse().map_err(|_| invalid("The marker is not valid."))?,
    };
    let size: usize = match text(body, "MaxRecords") {
        "" => 100,
        n => n
            .parse()
            .ok()
            .filter(|n| (20..=100).contains(n))
            .ok_or_else(|| invalid("MaxRecords must be between 20 and 100."))?,
    };
    let mut out = Map::new();
    if start.saturating_add(size) < all.len() {
        out.insert("Marker".into(), json!((start + size).to_string()));
    }
    let items: Vec<Value> = all.into_iter().skip(start).take(size).collect();
    out.insert(name.into(), Value::Array(items));
    Ok(Value::Object(out))
}

fn item_name(key: &str) -> Option<&'static str> {
    Some(match key.strip_prefix("xml.item.")? {
        "Clusters" => "Cluster",
        "ClusterSubnetGroups" => "ClusterSubnetGroup",
        "Subnets" => "Subnet",
        "Snapshots" => "Snapshot",
        "Tags" => "Tag",
        "ParameterGroups" | "ClusterParameterGroups" => "ClusterParameterGroup",
        "Parameters" => "Parameter",
        "TaggedResources" => "TaggedResource",
        "VpcSecurityGroups" => "VpcSecurityGroup",
        "IamRoles" => "ClusterIamRole",
        _ => return None,
    })
}

struct Redshift {
    host: Host,
    records: Store<Value>,
    /// Held over every read-modify-write of the records.
    changes: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Redshift {
        host: host.clone(),
        records: Store::new(host.state.clone(), "redshift"),
        changes: Mutex::new(()),
    })
}

impl Redshift {
    fn now(&self) -> String {
        let t = self.host.clock.now();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        )
    }

    fn get(&self, ctx: &RequestContext, kind: &str, id: &str) -> Option<Value> {
        self.records.get(&ctx.sandbox, &key(ctx, kind, id))
    }

    fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        record: &Value,
    ) -> Result<(), CloudError> {
        self.records.put(&ctx.sandbox, &key(ctx, kind, id), record)
    }

    fn remove(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.records.delete(&ctx.sandbox, &key(ctx, kind, id));
    }

    fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<Value> {
        self.records
            .list(&ctx.sandbox, &key(ctx, kind, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }

    fn cluster(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let id = id.to_ascii_lowercase();
        self.get(ctx, CLUSTER, &id)
            .ok_or_else(|| fault("ClusterNotFound", 404, format!("Cluster {id} not found.")))
    }

    fn subnet_group(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        self.get(ctx, SUBNETS, &name.to_ascii_lowercase())
            .ok_or_else(|| {
                fault(
                    "ClusterSubnetGroupNotFoundFault",
                    400,
                    format!("Cluster subnet group {name} not found."),
                )
            })
    }

    fn builtin_group(family: &str) -> Value {
        json!({
            "ParameterGroupName": format!("default.{family}"),
            "ParameterGroupFamily": family,
            "Description": format!("Default parameter group for {family}"),
            "Tags": [],
        })
    }

    fn parameter_group(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let name = name.to_ascii_lowercase();
        let builtin = FAMILIES
            .iter()
            .find(|f| name == format!("default.{f}"))
            .map(|f| Self::builtin_group(f));
        builtin
            .or_else(|| self.get(ctx, PARAMETERS, &name))
            .ok_or_else(|| {
                fault(
                    "ClusterParameterGroupNotFound",
                    404,
                    format!("ParameterGroup {name} not found."),
                )
            })
    }

    // ----- clusters

    fn apply_settings(
        &self,
        ctx: &RequestContext,
        cluster: &mut Value,
        body: &Value,
    ) -> Result<(), CloudError> {
        for k in SETTINGS {
            if let Some(v) = body.get(k) {
                cluster[k] = v.clone();
            }
        }
        if !NODE_TYPES.contains(&text(cluster, "NodeType")) {
            return Err(invalid(format!(
                "Invalid node type: {}",
                text(cluster, "NodeType")
            )));
        }
        if let Some(group) = body
            .get("ClusterParameterGroupName")
            .and_then(Value::as_str)
        {
            let name = self.parameter_group(ctx, group)?["ParameterGroupName"].clone();
            cluster["ClusterParameterGroups"] =
                json!([{"ParameterGroupName": name, "ParameterApplyStatus": "in-sync"}]);
        }
        let groups = list(body, "VpcSecurityGroupIds", "VpcSecurityGroupId");
        if !groups.is_empty() {
            cluster["VpcSecurityGroups"] = groups
                .into_iter()
                .map(|g| json!({"VpcSecurityGroupId": g, "Status": "active"}))
                .collect();
        }
        if let Some(port) = body.get("Port").and_then(Value::as_str) {
            let port: u16 = port
                .parse()
                .ok()
                .filter(|p| (5431..=5455).contains(p) || (8191..=8215).contains(p))
                .ok_or_else(|| invalid("The port is not in an allowed range."))?;
            cluster["Endpoint"]["Port"] = json!(port);
        }
        Ok(())
    }

    /// `ClusterType` and `NumberOfNodes` must agree.
    fn size(cluster: &mut Value, body: &Value) -> Result<(), CloudError> {
        let asked: Option<u64> = match text(body, "NumberOfNodes") {
            "" => None,
            n => Some(
                n.parse()
                    .map_err(|_| invalid("NumberOfNodes is not a number."))?,
            ),
        };
        let current = cluster["NumberOfNodes"].as_u64().unwrap_or(1);
        let nodes = match text(body, "ClusterType") {
            "single-node" if asked.is_some_and(|n| n != 1) => {
                return Err(fault(
                    "InvalidParameterCombination",
                    400,
                    "A single-node cluster has one node.",
                ))
            }
            "single-node" => 1,
            "multi-node" | "" => asked.unwrap_or(current),
            other => return Err(invalid(format!("Invalid cluster type: {other}"))),
        };
        if text(body, "ClusterType") == "multi-node" && nodes < 2 {
            return Err(invalid("A multi-node cluster needs at least 2 nodes."));
        }
        if !(1..=128).contains(&nodes) {
            return Err(invalid("NumberOfNodes is out of range."));
        }
        cluster["NumberOfNodes"] = json!(nodes);
        Ok(())
    }

    fn new_cluster(
        &self,
        ctx: &RequestContext,
        id: &str,
        body: &Value,
        base: Map<String, Value>,
    ) -> Result<Value, CloudError> {
        if self.get(ctx, CLUSTER, id).is_some() {
            return Err(fault("ClusterAlreadyExists", 400, "Cluster already exists"));
        }
        let (_, region) = location(ctx);
        let zone = match text(body, "AvailabilityZone") {
            "" => format!("{region}a"),
            z => z.to_string(),
        };
        let mut tags = Vec::new();
        tags_of(body, &mut tags)?;
        let mut cluster = json!({
            "ClusterIdentifier": id,
            "ClusterStatus": "available",
            "ClusterAvailabilityStatus": "Available",
            "ClusterCreateTime": self.now(),
            "AutomatedSnapshotRetentionPeriod": "1",
            "ManualSnapshotRetentionPeriod": "-1",
            "PreferredMaintenanceWindow": "sat:10:00-sat:10:30",
            "ClusterVersion": "1.0",
            "AllowVersionUpgrade": "true",
            "AvailabilityZoneRelocationStatus": "disabled",
            "MultiAZ": "Disabled",
            "MaintenanceTrackName": "current",
            "PubliclyAccessible": "false",
            "EnhancedVpcRouting": "false",
            "Encrypted": "true",
            "AvailabilityZone": zone,
            "NumberOfNodes": 1,
            "VpcSecurityGroups": [],
            "IamRoles": [],
            "ClusterParameterGroups": [{
                "ParameterGroupName": "default.redshift-2.0",
                "ParameterApplyStatus": "in-sync",
            }],
            "Endpoint": {
                "Address": format!("{id}.{}.{region}.redshift.amazonaws.com", self.host.ids.hex(12)),
                "Port": 5439,
            },
            "ClusterNamespaceArn": arn(ctx, "namespace", &self.host.ids.uuid().to_string()),
            "Tags": tags,
        });
        for (k, v) in base {
            cluster[k] = v;
        }
        self.apply_settings(ctx, &mut cluster, body)?;
        Self::size(&mut cluster, body)?;
        attach_roles(&mut cluster, body, "IamRoles")?;
        if let Some(group) = body.get("ClusterSubnetGroupName").and_then(Value::as_str) {
            cluster["ClusterSubnetGroupName"] =
                self.subnet_group(ctx, group)?["ClusterSubnetGroupName"].clone();
        }
        self.put(ctx, CLUSTER, id, &cluster)?;
        Ok(cluster)
    }

    fn create_cluster(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        only(
            body,
            &[
                "ClusterIdentifier",
                "IamRoles",
                "DefaultIamRoleArn",
                "DBName",
                "ClusterType",
                "NumberOfNodes",
                "MasterUsername",
                "MasterUserPassword",
                "VpcSecurityGroupIds",
                "ClusterSubnetGroupName",
                "ClusterParameterGroupName",
                "AvailabilityZone",
                "Port",
                "Tags",
            ],
        )?;
        let id = identifier(body, "ClusterIdentifier")?;
        required(body, "NodeType")?;
        password(required(body, "MasterUserPassword")?)?;
        let mut base = Map::new();
        base.insert(
            "MasterUsername".into(),
            json!(required(body, "MasterUsername")?),
        );
        let db = match text(body, "DBName") {
            "" => "dev",
            d => d,
        };
        base.insert("DBName".into(), json!(db));
        let mut cluster = self.new_cluster(ctx, &id, body, base)?;
        cluster["ClusterStatus"] = json!("creating");
        Ok(json!({ "Cluster": cluster }))
    }

    fn modify_cluster(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        only(
            body,
            &[
                "ClusterIdentifier",
                "NewClusterIdentifier",
                "ClusterType",
                "NumberOfNodes",
                "MasterUserPassword",
                "VpcSecurityGroupIds",
                "ClusterParameterGroupName",
                "Port",
            ],
        )?;
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let id = text(&cluster, "ClusterIdentifier").to_string();
        if text(&cluster, "ClusterStatus") != "available" {
            return Err(fault(
                "InvalidClusterState",
                400,
                "The cluster is not available.",
            ));
        }
        if let Some(p) = body.get("MasterUserPassword").and_then(Value::as_str) {
            password(p)?;
        }
        self.apply_settings(ctx, &mut cluster, body)?;
        Self::size(&mut cluster, body)?;
        let renamed = match body.get("NewClusterIdentifier") {
            Some(_) => identifier(body, "NewClusterIdentifier")?,
            None => id.clone(),
        };
        if renamed != id {
            if self.get(ctx, CLUSTER, &renamed).is_some() {
                return Err(fault("ClusterAlreadyExists", 400, "Cluster already exists"));
            }
            cluster["ClusterIdentifier"] = json!(renamed);
            self.remove(ctx, CLUSTER, &id);
        }
        self.put(ctx, CLUSTER, &renamed, &cluster)?;
        Ok(json!({ "Cluster": cluster }))
    }

    fn modify_roles(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let gone = list(body, "RemoveIamRoles", "IamRoleArn");
        if let Some(roles) = cluster["IamRoles"].as_array_mut() {
            roles.retain(|r| !gone.contains(&r["IamRoleArn"]));
        }
        if gone.contains(&cluster["DefaultIamRoleArn"]) {
            if let Some(c) = cluster.as_object_mut() {
                c.remove("DefaultIamRoleArn");
            }
        }
        attach_roles(&mut cluster, body, "AddIamRoles")?;
        let id = text(&cluster, "ClusterIdentifier").to_string();
        self.put(ctx, CLUSTER, &id, &cluster)?;
        Ok(json!({ "Cluster": cluster }))
    }

    fn snapshot(
        &self,
        ctx: &RequestContext,
        cluster: &Value,
        id: &str,
        tags: Vec<Value>,
        retention: &str,
    ) -> Result<Value, CloudError> {
        if self
            .all(ctx, SNAPSHOT)
            .iter()
            .any(|s| text(s, "SnapshotIdentifier") == id)
        {
            return Err(fault(
                "ClusterSnapshotAlreadyExists",
                400,
                "Snapshot already exists",
            ));
        }
        let mut snapshot = json!({
            "SnapshotIdentifier": id,
            "SnapshotType": "manual",
            "Status": "available",
            "SnapshotCreateTime": self.now(),
            "ManualSnapshotRetentionPeriod": retention,
            "OwnerAccount": location(ctx).0,
            "Port": cluster["Endpoint"]["Port"],
            "Tags": tags,
        });
        for k in [
            "ClusterIdentifier",
            "ClusterCreateTime",
            "MasterUsername",
            "ClusterVersion",
            "NodeType",
            "NumberOfNodes",
            "DBName",
            "Encrypted",
            "AvailabilityZone",
            "EnhancedVpcRouting",
        ] {
            snapshot[k] = cluster[k].clone();
        }
        self.put(ctx, SNAPSHOT, id, &snapshot)?;
        Ok(snapshot)
    }

    fn find_snapshot(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.get(ctx, SNAPSHOT, &id.to_ascii_lowercase())
            .ok_or_else(|| {
                fault(
                    "ClusterSnapshotNotFound",
                    404,
                    format!("Snapshot {id} not found."),
                )
            })
    }

    fn delete_cluster(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        let id = text(&cluster, "ClusterIdentifier").to_string();
        let skip = text(body, "SkipFinalClusterSnapshot") == "true";
        match (skip, text(body, "FinalClusterSnapshotIdentifier")) {
            (true, "") => {}
            (false, "") => {
                return Err(fault(
                    "InvalidParameterCombination",
                    400,
                    "FinalClusterSnapshotIdentifier is required unless SkipFinalClusterSnapshot is set.",
                ))
            }
            (true, _) => {
                return Err(fault(
                    "InvalidParameterCombination",
                    400,
                    "FinalClusterSnapshotIdentifier cannot be used with SkipFinalClusterSnapshot.",
                ))
            }
            (false, _) => {
                let last = identifier(body, "FinalClusterSnapshotIdentifier")?;
                let retention = match text(body, "FinalClusterSnapshotRetentionPeriod") {
                    "" => "-1",
                    r => r,
                };
                self.snapshot(ctx, &cluster, &last, vec![], retention)?;
            }
        }
        self.remove(ctx, CLUSTER, &id);
        cluster["ClusterStatus"] = json!("deleting");
        Ok(json!({ "Cluster": cluster }))
    }

    fn set_status(
        &self,
        ctx: &RequestContext,
        body: &Value,
        from: &str,
        to: &str,
    ) -> Result<Value, CloudError> {
        let mut cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
        if text(&cluster, "ClusterStatus") != from {
            return Err(fault(
                "InvalidClusterState",
                400,
                format!("The cluster is not {from}."),
            ));
        }
        cluster["ClusterStatus"] = json!(to);
        let id = text(&cluster, "ClusterIdentifier").to_string();
        self.put(ctx, CLUSTER, &id, &cluster)?;
        Ok(json!({ "Cluster": cluster }))
    }

    // ----- tags

    /// The stored record `ResourceName` names. An empty account is the caller's, as a client that
    /// skips its account lookup sends it.
    fn tag_target(
        &self,
        ctx: &RequestContext,
        name: &str,
    ) -> Result<(&'static str, String, Value), CloudError> {
        let (account, region) = location(ctx);
        let found = name
            .strip_prefix(&format!("arn:aws:redshift:{region}:"))
            .and_then(|rest| rest.split_once(':'))
            .filter(|(a, _)| a.is_empty() || *a == account)
            .and_then(|(_, rest)| rest.split_once(':'))
            .and_then(|(kind, id)| {
                let kind = [CLUSTER, SUBNETS, PARAMETERS, SNAPSHOT]
                    .into_iter()
                    .find(|k| *k == kind)?;
                let id = match kind {
                    SNAPSHOT => id.split_once('/')?.1,
                    _ => id,
                };
                Some((kind, id.to_string(), self.get(ctx, kind, id)?))
            });
        found.ok_or_else(|| {
            fault(
                "ResourceNotFoundFault",
                404,
                format!("Resource {name} not found."),
            )
        })
    }

    fn describe_tags(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let mut rows = Vec::new();
        let mut add = |kind: &str, name: String, record: &Value| {
            for tag in record["Tags"].as_array().into_iter().flatten() {
                let keys = list(body, "TagKeys", "TagKey");
                let values = list(body, "TagValues", "TagValue");
                let asked = keys.is_empty() && values.is_empty()
                    || keys.contains(&tag["Key"])
                    || values.contains(&tag["Value"]);
                if asked {
                    rows.push(json!({"Tag": tag, "ResourceName": name, "ResourceType": kind}));
                }
            }
        };
        match text(body, "ResourceName") {
            "" => {
                let wanted = text(body, "ResourceType");
                for kind in [CLUSTER, SUBNETS, PARAMETERS, SNAPSHOT] {
                    if !wanted.is_empty() && wanted != kind {
                        continue;
                    }
                    for record in self.all(ctx, kind) {
                        let id = match kind {
                            CLUSTER => text(&record, "ClusterIdentifier").to_string(),
                            SUBNETS => text(&record, "ClusterSubnetGroupName").to_string(),
                            PARAMETERS => text(&record, "ParameterGroupName").to_string(),
                            _ => format!(
                                "{}/{}",
                                text(&record, "ClusterIdentifier"),
                                text(&record, "SnapshotIdentifier")
                            ),
                        };
                        add(kind, arn(ctx, kind, &id), &record);
                    }
                }
            }
            name => {
                let (kind, _, record) = self.tag_target(ctx, name)?;
                add(kind, name.to_string(), &record);
            }
        }
        page(rows, "TaggedResources", body)
    }

    // ----- parameters

    fn parameters(&self, group: &Value, source: &str) -> Vec<Value> {
        DEFAULTS
            .iter()
            .map(|(name, default, kind, apply)| {
                let set = group["Values"].get(*name).and_then(Value::as_str);
                json!({
                    "ParameterName": name,
                    "ParameterValue": set.unwrap_or(default),
                    "DataType": kind,
                    "ApplyType": apply,
                    "IsModifiable": true,
                    "Source": if set.is_some() { "user" } else { "engine-default" },
                })
            })
            .filter(|p| source.is_empty() || text(p, "Source") == source)
            .collect()
    }

    fn change_parameters(
        &self,
        ctx: &RequestContext,
        body: &Value,
        reset: bool,
    ) -> Result<Value, CloudError> {
        let name = required(body, "ParameterGroupName")?.to_ascii_lowercase();
        let mut group = self.parameter_group(ctx, &name)?;
        if name.starts_with("default.") {
            return Err(fault(
                "InvalidClusterParameterGroupState",
                400,
                "A default parameter group cannot be modified.",
            ));
        }
        let mut values = group["Values"].as_object().cloned().unwrap_or_default();
        let given = list(body, "Parameters", "Parameter");
        if reset && text(body, "ResetAllParameters") == "true" {
            values.clear();
        } else if given.is_empty() {
            return Err(fault("MissingParameter", 400, "Parameters is required."));
        }
        for p in given {
            let parameter = text(&p, "ParameterName");
            if !DEFAULTS.iter().any(|d| d.0 == parameter) {
                return Err(invalid(format!(
                    "Could not find parameter with name: {parameter}"
                )));
            }
            if reset {
                values.remove(parameter);
            } else {
                values.insert(parameter.into(), json!(required(&p, "ParameterValue")?));
            }
        }
        group["Values"] = Value::Object(values);
        self.put(ctx, PARAMETERS, &name, &group)?;
        Ok(json!({
            "ParameterGroupName": name,
            "ParameterGroupStatus": "Your parameter group has been updated.",
        }))
    }

    fn serve(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _held = self
            .changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match op {
            "CreateCluster" => self.create_cluster(ctx, body),
            "DescribeClusters" => {
                let all = match text(body, "ClusterIdentifier") {
                    "" => self.all(ctx, CLUSTER),
                    id => vec![self.cluster(ctx, id)?],
                };
                let all = all.into_iter().filter(|c| tagged_like(c, body)).collect();
                page(all, "Clusters", body)
            }
            "ModifyCluster" => self.modify_cluster(ctx, body),
            "DeleteCluster" => self.delete_cluster(ctx, body),
            "RebootCluster" => self.set_status(ctx, body, "available", "available"),
            "ModifyClusterIamRoles" => {
                only(
                    body,
                    &[
                        "ClusterIdentifier",
                        "AddIamRoles",
                        "RemoveIamRoles",
                        "DefaultIamRoleArn",
                    ],
                )?;
                self.modify_roles(ctx, body)
            }
            "PauseCluster" => self.set_status(ctx, body, "available", "paused"),
            "ResumeCluster" => self.set_status(ctx, body, "paused", "available"),
            "DescribeLoggingStatus" => {
                self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
                Ok(json!({"LoggingEnabled": false}))
            }
            "CreateClusterSubnetGroup" | "ModifyClusterSubnetGroup" => {
                let name = required(body, "ClusterSubnetGroupName")?.to_ascii_lowercase();
                let subnets = list(body, "SubnetIds", "SubnetIdentifier");
                if subnets.is_empty() {
                    return Err(fault("InvalidSubnet", 400, "SubnetIds is required."));
                }
                let mut group = if op == "CreateClusterSubnetGroup" {
                    if name == "default" || self.get(ctx, SUBNETS, &name).is_some() {
                        return Err(fault(
                            "ClusterSubnetGroupAlreadyExists",
                            400,
                            "Cluster subnet group already exists",
                        ));
                    }
                    let mut tags = Vec::new();
                    tags_of(body, &mut tags)?;
                    json!({
                        "ClusterSubnetGroupName": name,
                        "Description": required(body, "Description")?,
                        "SubnetGroupStatus": "Complete",
                        "Tags": tags,
                    })
                } else {
                    self.subnet_group(ctx, &name)?
                };
                if let Some(d) = body.get("Description") {
                    group["Description"] = d.clone();
                }
                group["Subnets"] = subnets
                    .into_iter()
                    .map(|s| json!({"SubnetIdentifier": s, "SubnetStatus": "Active"}))
                    .collect();
                self.put(ctx, SUBNETS, &name, &group)?;
                Ok(json!({ "ClusterSubnetGroup": group }))
            }
            "DescribeClusterSubnetGroups" => {
                let all = match text(body, "ClusterSubnetGroupName") {
                    "" => self.all(ctx, SUBNETS),
                    name => vec![self.subnet_group(ctx, name)?],
                };
                let all = all.into_iter().filter(|g| tagged_like(g, body)).collect();
                page(all, "ClusterSubnetGroups", body)
            }
            "DeleteClusterSubnetGroup" => {
                let name = required(body, "ClusterSubnetGroupName")?.to_ascii_lowercase();
                self.subnet_group(ctx, &name)?;
                if self
                    .all(ctx, CLUSTER)
                    .iter()
                    .any(|c| text(c, "ClusterSubnetGroupName") == name)
                {
                    return Err(fault(
                        "InvalidClusterSubnetGroupStateFault",
                        400,
                        "The subnet group is in use.",
                    ));
                }
                self.remove(ctx, SUBNETS, &name);
                Ok(json!({}))
            }
            "CreateClusterParameterGroup" => {
                let name = required(body, "ParameterGroupName")?.to_ascii_lowercase();
                let family = required(body, "ParameterGroupFamily")?;
                if !FAMILIES.contains(&family) {
                    return Err(invalid(format!("Unknown parameter group family {family}.")));
                }
                if self.parameter_group(ctx, &name).is_ok() {
                    return Err(fault(
                        "ClusterParameterGroupAlreadyExists",
                        400,
                        "Parameter group already exists",
                    ));
                }
                let name = identifier(body, "ParameterGroupName")?;
                let mut tags = Vec::new();
                tags_of(body, &mut tags)?;
                let group = json!({
                    "ParameterGroupName": name,
                    "ParameterGroupFamily": family,
                    "Description": required(body, "Description")?,
                    "Tags": tags,
                });
                self.put(ctx, PARAMETERS, &name, &group)?;
                Ok(json!({ "ClusterParameterGroup": group }))
            }
            "DescribeClusterParameterGroups" => {
                let all = match text(body, "ParameterGroupName") {
                    "" => FAMILIES
                        .iter()
                        .map(|f| Self::builtin_group(f))
                        .chain(self.all(ctx, PARAMETERS))
                        .collect(),
                    name => vec![self.parameter_group(ctx, name)?],
                };
                let all = all
                    .into_iter()
                    .filter(|g| tagged_like(g, body))
                    .map(|mut g| {
                        if let Some(o) = g.as_object_mut() {
                            o.remove("Values");
                        }
                        g
                    })
                    .collect();
                page(all, "ParameterGroups", body)
            }
            "DescribeClusterParameters" => {
                let group = self.parameter_group(ctx, required(body, "ParameterGroupName")?)?;
                page(
                    self.parameters(&group, text(body, "Source")),
                    "Parameters",
                    body,
                )
            }
            "ModifyClusterParameterGroup" => self.change_parameters(ctx, body, false),
            "ResetClusterParameterGroup" => self.change_parameters(ctx, body, true),
            "DeleteClusterParameterGroup" => {
                let name = required(body, "ParameterGroupName")?.to_ascii_lowercase();
                self.parameter_group(ctx, &name)?;
                let used = self
                    .all(ctx, CLUSTER)
                    .iter()
                    .any(|c| text(&c["ClusterParameterGroups"][0], "ParameterGroupName") == name);
                if used || name.starts_with("default.") {
                    return Err(fault(
                        "InvalidClusterParameterGroupState",
                        400,
                        "The parameter group is in use.",
                    ));
                }
                self.remove(ctx, PARAMETERS, &name);
                Ok(json!({}))
            }
            "CreateClusterSnapshot" => {
                let cluster = self.cluster(ctx, required(body, "ClusterIdentifier")?)?;
                let id = identifier(body, "SnapshotIdentifier")?;
                let mut tags = Vec::new();
                tags_of(body, &mut tags)?;
                let retention = match text(body, "ManualSnapshotRetentionPeriod") {
                    "" => "-1",
                    r => r,
                };
                Ok(json!({"Snapshot": self.snapshot(ctx, &cluster, &id, tags, retention)?}))
            }
            "DescribeClusterSnapshots" => {
                let all = match text(body, "SnapshotIdentifier") {
                    "" => self.all(ctx, SNAPSHOT),
                    id => vec![self.find_snapshot(ctx, id)?],
                };
                let cluster = text(body, "ClusterIdentifier").to_ascii_lowercase();
                let kind = text(body, "SnapshotType");
                let all = all
                    .into_iter()
                    .filter(|s| cluster.is_empty() || text(s, "ClusterIdentifier") == cluster)
                    .filter(|s| kind.is_empty() || text(s, "SnapshotType") == kind)
                    .filter(|s| tagged_like(s, body))
                    .collect();
                page(all, "Snapshots", body)
            }
            "DeleteClusterSnapshot" => {
                let mut snapshot =
                    self.find_snapshot(ctx, required(body, "SnapshotIdentifier")?)?;
                let id = text(&snapshot, "SnapshotIdentifier").to_string();
                self.remove(ctx, SNAPSHOT, &id);
                snapshot["Status"] = json!("deleted");
                Ok(json!({ "Snapshot": snapshot }))
            }
            "RestoreFromClusterSnapshot" => {
                only(
                    body,
                    &[
                        "ClusterIdentifier",
                        "SnapshotIdentifier",
                        "SnapshotClusterIdentifier",
                        "ClusterSubnetGroupName",
                        "ClusterParameterGroupName",
                        "VpcSecurityGroupIds",
                        "AvailabilityZone",
                        "Port",
                        "NumberOfNodes",
                        "IamRoles",
                        "DefaultIamRoleArn",
                    ],
                )?;
                let snapshot = self.find_snapshot(ctx, required(body, "SnapshotIdentifier")?)?;
                let id = identifier(body, "ClusterIdentifier")?;
                let base = [
                    "NodeType",
                    "NumberOfNodes",
                    "MasterUsername",
                    "DBName",
                    "ClusterVersion",
                    "Encrypted",
                    "EnhancedVpcRouting",
                ]
                .into_iter()
                .map(|k| (k.to_string(), snapshot[k].clone()))
                .collect();
                let mut cluster = self.new_cluster(ctx, &id, body, base)?;
                cluster["ClusterStatus"] = json!("creating");
                Ok(json!({ "Cluster": cluster }))
            }
            "CreateTags" | "DeleteTags" => {
                let (kind, id, mut record) =
                    self.tag_target(ctx, required(body, "ResourceName")?)?;
                let mut tags = record["Tags"].as_array().cloned().unwrap_or_default();
                if op == "CreateTags" {
                    tags_of(body, &mut tags)?;
                } else {
                    let keys = list(body, "TagKeys", "TagKey");
                    tags.retain(|t| !keys.contains(&t["Key"]));
                }
                record["Tags"] = Value::Array(tags);
                self.put(ctx, kind, &id, &record)?;
                Ok(json!({}))
            }
            "DescribeTags" => self.describe_tags(ctx, body),
            other => Err(CloudError::not_implemented("redshift", other)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Redshift {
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
        let value = self.serve(ctx, meta.name, &input.body)?;
        let style = xml::Style {
            default_item: "member",
            hint: &item_name,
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
