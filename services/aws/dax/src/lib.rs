#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod events;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// EC2's subnet records, read to report a subnet group's VPC and zones.
const EC2_SUBNET: &str = "subnet";
const PORT: u16 = 8111;
const DEFAULT_PARAMETER_GROUP: &str = "default.dax1.0";
const MAX_NODES: i64 = 10;

/// Subnet groups, parameter groups and clusters. Clusters are `available` as soon as they
/// are created and report one node per replica.
pub struct Dax {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Dax {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

#[derive(Clone, Copy)]
struct Kind {
    ty: &'static str,
    label: &'static str,
    not_found: &'static str,
    exists: &'static str,
}

const SUBNET_GROUP: Kind = Kind {
    ty: "subnet-group",
    label: "Subnet group",
    not_found: "SubnetGroupNotFoundFault",
    exists: "SubnetGroupAlreadyExistsFault",
};
const PARAMETER_GROUP: Kind = Kind {
    ty: "parameter-group",
    label: "Parameter group",
    not_found: "ParameterGroupNotFoundFault",
    exists: "ParameterGroupAlreadyExistsFault",
};
const CLUSTER: Kind = Kind {
    ty: "dax-cluster",
    label: "Cluster",
    not_found: "ClusterNotFoundFault",
    exists: "ClusterAlreadyExistsFault",
};

const DEFAULT_PARAMETERS: [(&str, &str, &str); 2] = [
    (
        "query-ttl-millis",
        "300000",
        "Duration in milliseconds for queries to remain cached",
    ),
    (
        "record-ttl-millis",
        "300000",
        "Duration in milliseconds for records to remain valid in cache",
    ),
];

fn fault(code: &str, msg: impl Into<String>) -> CloudError {
    let kind = if code.contains("NotFound") {
        ErrorKind::NotFound
    } else if code.contains("AlreadyExists") {
        ErrorKind::AlreadyExists
    } else {
        ErrorKind::InvalidArgument
    };
    CloudError::new(kind, msg).with_code(code).with_status(400)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .into_iter()
        .flatten()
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

fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

fn merge_tags(existing: &mut Vec<Value>, add: &[Value]) {
    for t in add {
        existing.retain(|e| e["Key"] != t["Key"]);
        existing.push(t.clone());
    }
}

fn same(v: &Value, name: &str) -> bool {
    v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name))
}

fn endpoint(host: String) -> Value {
    json!({ "Address": host, "Port": PORT, "URL": format!("dax://{host}") })
}

impl Dax {
    fn key(ctx: &RequestContext, name: &str) -> String {
        format!("{}/{}", parent(ctx), name.to_ascii_lowercase())
    }

    fn find(&self, ctx: &RequestContext, kind: Kind, name: &str) -> Result<CrudRecord, CloudError> {
        self.engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, name))
            .ok_or_else(|| fault(kind.not_found, format!("{} {name} not found.", kind.label)))
    }

    /// Looks up a parameter group's body, including the built-in default group.
    fn parameter_body(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        if name.eq_ignore_ascii_case(DEFAULT_PARAMETER_GROUP) {
            return Ok(json!({
                "ParameterGroupName": DEFAULT_PARAMETER_GROUP,
                "Description": "Default parameter group for dax1.0",
                "_values": {},
            }));
        }
        self.find(ctx, PARAMETER_GROUP, name).map(|r| r.body)
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        name: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        if name.is_empty() {
            return Err(fault(
                "InvalidParameterValueException",
                "A name must be specified.",
            ));
        }
        if self
            .engine
            .get(&ctx.sandbox, kind.ty, &Self::key(ctx, name))
            .is_some()
        {
            return Err(fault(
                kind.exists,
                format!("{} {name} already exists.", kind.label),
            ));
        }
        let t = CrudTarget {
            id: Self::key(ctx, name),
            name: name.to_string(),
            parent: parent(ctx),
        };
        self.engine
            .create(&ctx.sandbox, kind.ty, &t, body.clone())?;
        Ok(public(body))
    }

    fn list(
        &self,
        ctx: &RequestContext,
        kind: Kind,
        names: Vec<String>,
    ) -> Result<Vec<Value>, CloudError> {
        if names.is_empty() {
            let mut recs = self.engine.list(&ctx.sandbox, kind.ty, &parent(ctx));
            recs.sort_by_key(|r| r.created);
            let builtin = (kind.ty == PARAMETER_GROUP.ty)
                .then(|| {
                    self.parameter_body(ctx, DEFAULT_PARAMETER_GROUP)
                        .map(public)
                })
                .transpose()?;
            return Ok(builtin
                .into_iter()
                .chain(recs.into_iter().map(|r| public(r.body)))
                .collect());
        }
        names
            .iter()
            .map(|n| {
                if kind.ty == PARAMETER_GROUP.ty {
                    self.parameter_body(ctx, n).map(public)
                } else {
                    self.find(ctx, kind, n).map(|r| public(r.body))
                }
            })
            .collect()
    }

    fn subnets(
        &self,
        ctx: &RequestContext,
        ids: &[String],
    ) -> Result<(Value, Vec<Value>), CloudError> {
        let (_, region) = account_region(ctx);
        let mut vpc = Value::Null;
        let mut mixed = false;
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
                    mixed |= !vpc.is_null() && vpc != r.body["VpcId"];
                    vpc = r.body["VpcId"].clone();
                }
                json!({"SubnetIdentifier": id, "SubnetAvailabilityZone": az, "SupportedNetworkTypes": ["ipv4"]})
            })
            .collect();
        if mixed {
            return Err(fault(
                "SubnetNotAllowedFault",
                "All subnets in a subnet group must belong to the same VPC.",
            ));
        }
        Ok((vpc, subnets))
    }

    fn subnet_group(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "SubnetGroupName");
        match op {
            "CreateSubnetGroup" | "UpdateSubnetGroup" => {
                let ids = strings(b.get("SubnetIds"));
                if op == "CreateSubnetGroup" && ids.is_empty() {
                    return Err(fault(
                        "InvalidParameterValueException",
                        "At least one subnet ID must be specified.",
                    ));
                }
                if op == "CreateSubnetGroup" {
                    let (vpc, subnets) = self.subnets(ctx, &ids)?;
                    let body = json!({
                        "SubnetGroupName": name,
                        "Description": b.get("Description").cloned().unwrap_or(json!("")),
                        "VpcId": vpc,
                        "Subnets": subnets,
                        "SupportedNetworkTypes": ["ipv4"],
                    });
                    let g = self.insert(ctx, SUBNET_GROUP, name, body)?;
                    return Ok(json!({ "SubnetGroup": g }));
                }
                let rec = self.find(ctx, SUBNET_GROUP, name)?;
                let mut body = rec.body.clone();
                if let Some(d) = b.get("Description").filter(|v| !v.is_null()) {
                    body["Description"] = d.clone();
                }
                if !ids.is_empty() {
                    let (vpc, subnets) = self.subnets(ctx, &ids)?;
                    body["VpcId"] = vpc;
                    body["Subnets"] = json!(subnets);
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "SubnetGroup": public(rec.body) }))
            }
            "DeleteSubnetGroup" => {
                let rec = self.find(ctx, SUBNET_GROUP, name)?;
                let used = self
                    .engine
                    .list(&ctx.sandbox, CLUSTER.ty, &parent(ctx))
                    .iter()
                    .any(|c| same(&c.body["SubnetGroup"], name));
                if used {
                    return Err(fault(
                        "SubnetGroupInUseFault",
                        format!("Subnet group {name} is currently in use."),
                    ));
                }
                self.engine.delete(&ctx.sandbox, SUBNET_GROUP.ty, &rec.id);
                Ok(json!({ "DeletionMessage": format!("Subnet group {name} has been deleted.") }))
            }
            _ => Ok(
                json!({ "SubnetGroups": self.list(ctx, SUBNET_GROUP, strings(b.get("SubnetGroupNames")))? }),
            ),
        }
    }

    fn parameters(values: &Value) -> Vec<Value> {
        DEFAULT_PARAMETERS
            .iter()
            .map(|(name, default, desc)| {
                let value = values.get(*name).and_then(Value::as_str).unwrap_or(default);
                json!({
                    "ParameterName": name, "ParameterType": "DEFAULT", "ParameterValue": value,
                    "NodeTypeSpecificValues": [], "Description": desc,
                    "Source": if values.get(*name).is_some() { "user" } else { "system" },
                    "DataType": "integer", "AllowedValues": "0-", "IsModifiable": "TRUE",
                    "ChangeType": "IMMEDIATE",
                })
            })
            .collect()
    }

    fn parameter_group(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "ParameterGroupName");
        if name.eq_ignore_ascii_case(DEFAULT_PARAMETER_GROUP) {
            match op {
                "CreateParameterGroup" => {
                    return Err(fault(
                        "ParameterGroupAlreadyExistsFault",
                        format!("Parameter group {name} already exists."),
                    ))
                }
                "UpdateParameterGroup" | "DeleteParameterGroup" => {
                    return Err(fault(
                        "InvalidParameterGroupStateFault",
                        "The default parameter group cannot be modified or deleted.",
                    ))
                }
                _ => {}
            }
        }
        match op {
            "CreateParameterGroup" => {
                let body = json!({
                    "ParameterGroupName": name,
                    "Description": b.get("Description").cloned().unwrap_or(json!("")),
                    "_values": {},
                });
                let g = self.insert(ctx, PARAMETER_GROUP, name, body)?;
                Ok(json!({ "ParameterGroup": g }))
            }
            "UpdateParameterGroup" => {
                let rec = self.find(ctx, PARAMETER_GROUP, name)?;
                let mut body = rec.body.clone();
                let known: Vec<&str> = DEFAULT_PARAMETERS.iter().map(|p| p.0).collect();
                for p in b["ParameterNameValues"].as_array().into_iter().flatten() {
                    let pname = str_of(p, "ParameterName");
                    if !known.contains(&pname) {
                        return Err(fault(
                            "InvalidParameterValueException",
                            format!("Unknown parameter {pname}."),
                        ));
                    }
                    body["_values"][pname] = p["ParameterValue"].clone();
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "ParameterGroup": public(rec.body) }))
            }
            "DeleteParameterGroup" => {
                let rec = self.find(ctx, PARAMETER_GROUP, name)?;
                let used = self
                    .engine
                    .list(&ctx.sandbox, CLUSTER.ty, &parent(ctx))
                    .iter()
                    .any(|c| same(&c.body["ParameterGroup"]["ParameterGroupName"], name));
                if used {
                    return Err(fault(
                        "InvalidParameterGroupStateFault",
                        format!("Parameter group {name} is currently in use."),
                    ));
                }
                self.engine
                    .delete(&ctx.sandbox, PARAMETER_GROUP.ty, &rec.id);
                Ok(
                    json!({ "DeletionMessage": format!("Parameter group {name} has been deleted.") }),
                )
            }
            "DescribeParameters" => {
                let body = self.parameter_body(ctx, name)?;
                let source = str_of(b, "Source");
                let params: Vec<Value> = Self::parameters(&body["_values"])
                    .into_iter()
                    .filter(|p| source.is_empty() || p["Source"] == source)
                    .collect();
                Ok(json!({ "Parameters": params }))
            }
            "DescribeDefaultParameters" => {
                Ok(json!({ "Parameters": Self::parameters(&json!({})) }))
            }
            _ => Ok(
                json!({ "ParameterGroups": self.list(ctx, PARAMETER_GROUP, strings(b.get("ParameterGroupNames")))? }),
            ),
        }
    }

    fn nodes(&self, ctx: &RequestContext, body: &mut Value, count: i64, zones: &[String]) {
        let (_, region) = account_region(ctx);
        let name = str_of(body, "ClusterName").to_ascii_lowercase();
        let suffix = str_of(body, "_suffix").to_string();
        let mut nodes: Vec<Value> = body["Nodes"].as_array().cloned().unwrap_or_default();
        nodes.truncate(count.max(0) as usize);
        let created = self.host.clock.now().unix_timestamp();
        while (nodes.len() as i64) < count {
            let i = nodes.len();
            let id = format!("{name}-{}", (b'a' + i as u8) as char);
            let az = zones
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("{region}{}", (b'a' + (i % 3) as u8) as char));
            nodes.push(json!({
                "NodeId": id,
                "Endpoint": endpoint(format!("{id}.{suffix}.nodes.dax-clusters.{region}.amazonaws.com")),
                "NodeCreateTime": created, "AvailabilityZone": az, "NodeStatus": "available",
                "ParameterGroupStatus": "in-sync",
            }));
        }
        body["TotalNodes"] = json!(nodes.len());
        body["ActiveNodes"] = json!(nodes.len());
        body["Nodes"] = json!(nodes);
    }

    fn cluster(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "ClusterName");
        let (account, region) = account_region(ctx);
        match op {
            "CreateCluster" => {
                for (field, label) in [("NodeType", "node type"), ("IamRoleArn", "IAM role")] {
                    if str_of(b, field).is_empty() {
                        return Err(fault(
                            "InvalidParameterValueException",
                            format!("An {label} must be specified."),
                        ));
                    }
                }
                let factor = b["ReplicationFactor"].as_i64().unwrap_or(1);
                if !(1..=MAX_NODES).contains(&factor) {
                    return Err(fault(
                        "InvalidParameterValueException",
                        format!("ReplicationFactor must be between 1 and {MAX_NODES}."),
                    ));
                }
                let subnet_group = match str_of(b, "SubnetGroupName") {
                    "" => json!("default"),
                    g => self.find(ctx, SUBNET_GROUP, g)?.body["SubnetGroupName"].clone(),
                };
                let params = match str_of(b, "ParameterGroupName") {
                    "" => json!(DEFAULT_PARAMETER_GROUP),
                    g => self.parameter_body(ctx, g)?["ParameterGroupName"].clone(),
                };
                let suffix: String = self.host.ids.uuid().simple().to_string()[..6].to_string();
                let lower = name.to_ascii_lowercase();
                let sse = b["SSESpecification"]["Enabled"].as_bool().unwrap_or(false);
                let mut body = json!({
                    "ClusterName": name,
                    "Description": b.get("Description").cloned().unwrap_or(json!("")),
                    "ClusterArn": format!("arn:aws:dax:{region}:{account}:cache/{name}"),
                    "NodeType": b["NodeType"],
                    "Status": "available",
                    "ClusterDiscoveryEndpoint": endpoint(format!("{lower}.{suffix}.dax-clusters.{region}.amazonaws.com")),
                    "NodeIdsToRemove": [],
                    "Nodes": [],
                    "PreferredMaintenanceWindow": b.get("PreferredMaintenanceWindow").cloned().unwrap_or(json!("sun:05:00-sun:06:00")),
                    "SubnetGroup": subnet_group,
                    "SecurityGroups": strings(b.get("SecurityGroupIds")).iter()
                        .map(|g| json!({"SecurityGroupIdentifier": g, "Status": "active"}))
                        .collect::<Vec<_>>(),
                    "IamRoleArn": b["IamRoleArn"],
                    "ParameterGroup": {"ParameterGroupName": params, "ParameterApplyStatus": "in-sync", "NodeIdsToReboot": []},
                    "SSEDescription": {"Status": if sse { "ENABLED" } else { "DISABLED" }},
                    "ClusterEndpointEncryptionType": b.get("ClusterEndpointEncryptionType").cloned().unwrap_or(json!("NONE")),
                    "NetworkType": b.get("NetworkType").cloned().unwrap_or(json!("ipv4")),
                    "_suffix": suffix,
                    "_tags": b.get("Tags").cloned().unwrap_or(json!([])),
                });
                if let Some(topic) = b.get("NotificationTopicArn").and_then(Value::as_str) {
                    body["NotificationConfiguration"] =
                        json!({"TopicArn": topic, "TopicStatus": "active"});
                }
                self.nodes(ctx, &mut body, factor, &strings(b.get("AvailabilityZones")));
                Ok(json!({ "Cluster": self.insert(ctx, CLUSTER, name, body)? }))
            }
            "DeleteCluster" => {
                let rec = self.find(ctx, CLUSTER, name)?;
                self.engine.delete(&ctx.sandbox, CLUSTER.ty, &rec.id);
                let mut body = public(rec.body);
                body["Status"] = json!("deleting");
                Ok(json!({ "Cluster": body }))
            }
            "DescribeClusters" => {
                Ok(json!({ "Clusters": self.list(ctx, CLUSTER, strings(b.get("ClusterNames")))? }))
            }
            _ => {
                let rec = self.find(ctx, CLUSTER, name)?;
                let mut body = rec.body.clone();
                match op {
                    "UpdateCluster" => {
                        for k in ["Description", "PreferredMaintenanceWindow"] {
                            if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                                body[k] = v.clone();
                            }
                        }
                        if let Some(g) = b.get("ParameterGroupName").and_then(Value::as_str) {
                            body["ParameterGroup"]["ParameterGroupName"] =
                                self.parameter_body(ctx, g)?["ParameterGroupName"].clone();
                        }
                        if b.get("SecurityGroupIds").is_some() {
                            body["SecurityGroups"] = json!(strings(b.get("SecurityGroupIds"))
                                .iter()
                                .map(|g| json!({"SecurityGroupIdentifier": g, "Status": "active"}))
                                .collect::<Vec<_>>());
                        }
                        if let Some(topic) = b.get("NotificationTopicArn").and_then(Value::as_str) {
                            let status = b
                                .get("NotificationTopicStatus")
                                .cloned()
                                .unwrap_or(json!("active"));
                            body["NotificationConfiguration"] =
                                json!({"TopicArn": topic, "TopicStatus": status});
                        }
                    }
                    "IncreaseReplicationFactor" | "DecreaseReplicationFactor" => {
                        let factor = b["NewReplicationFactor"].as_i64().unwrap_or(1);
                        let current = body["TotalNodes"].as_i64().unwrap_or(0);
                        let ok = if op.starts_with("Increase") {
                            factor > current && factor <= MAX_NODES
                        } else {
                            (1..current).contains(&factor)
                        };
                        if !ok {
                            return Err(fault(
                                "InvalidParameterValueException",
                                format!("NewReplicationFactor {factor} is not valid for a cluster of {current} nodes."),
                            ));
                        }
                        let mut zones = strings(b.get("AvailabilityZones"));
                        let existing: Vec<String> = body["Nodes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|n| str_of(n, "AvailabilityZone").to_string())
                            .collect();
                        zones.splice(0..0, existing);
                        self.nodes(ctx, &mut body, factor, &zones);
                    }
                    _ => {
                        let node = str_of(b, "NodeId");
                        let known = body["Nodes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|n| n["NodeId"] == node);
                        if !known {
                            return Err(fault(
                                "NodeNotFoundFault",
                                format!("Node {node} not found."),
                            ));
                        }
                    }
                }
                let rec = self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({ "Cluster": public(rec.body) }))
            }
        }
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let arn = str_of(b, "ResourceName");
        let name = arn
            .rsplit_once("cache/")
            .map(|(_, n)| n)
            .unwrap_or_default();
        if name.is_empty() || mcle_cloud_aws::foreign_arn(&ctx.scope, arn) {
            return Err(fault(
                "InvalidARNFault",
                format!("Invalid resource ARN {arn}."),
            ));
        }
        let rec = self.find(ctx, CLUSTER, name)?;
        let mut tags: Vec<Value> = rec.body["_tags"].as_array().cloned().unwrap_or_default();
        match op {
            "TagResource" => merge_tags(
                &mut tags,
                &b["Tags"].as_array().cloned().unwrap_or_default(),
            ),
            "UntagResource" => {
                let keys = strings(b.get("TagKeys"));
                tags.retain(|t| !keys.iter().any(|k| t["Key"] == k.as_str()));
            }
            _ => return Ok(json!({ "Tags": tags })),
        }
        let mut body = rec.body.clone();
        body["_tags"] = json!(tags);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({ "Tags": tags }))
    }

    fn handle(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        match op {
            "ListTags" | "TagResource" | "UntagResource" => self.tags(ctx, op, b),
            "DescribeEvents" => self.describe_events(ctx, b),
            "DescribeDefaultParameters" | "DescribeParameters" => self.parameter_group(ctx, op, b),
            _ if op.ends_with("SubnetGroup") || op == "DescribeSubnetGroups" => {
                self.subnet_group(ctx, op, b)
            }
            _ if op.ends_with("ParameterGroup") || op == "DescribeParameterGroups" => {
                self.parameter_group(ctx, op, b)
            }
            _ => self.cluster(ctx, op, b),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Dax {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let out = self.handle(ctx, meta.name, &input.body)?;
        self.note(ctx, meta.name, &out);
        Ok(OpOutput::json(out))
    }
}
