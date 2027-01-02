#![forbid(unsafe_code)]
//! Database Migration Service: subnet groups, replication instances, endpoints, tasks and
//! serverless replication configurations, as records. No data is moved.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_engine_crud::CrudEngine;
use mcle_engine_directory::PasswordHash;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Dms {
        host: host.clone(),
        records: Store::new(host.state.clone(), "dms"),
        crud: CrudEngine::new(host),
        lock: Mutex::new(()),
    })
}

struct Dms {
    host: Host,
    /// Keys are `{account}/{region}/{kind}/{identifier}`.
    records: Store<Value>,
    /// Read for the EC2 subnets a subnet group names.
    crud: CrudEngine,
    lock: Mutex<()>,
}

/// One kind of resource and how requests and responses name it.
struct Kind {
    key: &'static str,
    arn: &'static str,
    id: &'static str,
    arn_member: &'static str,
    /// The response member holding one resource, and the list of them.
    one: &'static str,
    many: &'static str,
    /// Filter names and the members they match.
    filters: &'static [(&'static str, &'static str)],
    /// Members a modification may change.
    modify: &'static [&'static str],
}

const GROUP: Kind = Kind {
    key: "subgrp",
    arn: "subgrp",
    id: "ReplicationSubnetGroupIdentifier",
    arn_member: "_arn",
    one: "ReplicationSubnetGroup",
    many: "ReplicationSubnetGroups",
    filters: &[(
        "replication-subnet-group-id",
        "ReplicationSubnetGroupIdentifier",
    )],
    modify: &["ReplicationSubnetGroupDescription"],
};

const INSTANCE: Kind = Kind {
    key: "rep",
    arn: "rep",
    id: "ReplicationInstanceIdentifier",
    arn_member: "ReplicationInstanceArn",
    one: "ReplicationInstance",
    many: "ReplicationInstances",
    filters: &[
        ("replication-instance-arn", "ReplicationInstanceArn"),
        ("replication-instance-id", "ReplicationInstanceIdentifier"),
        ("replication-instance-class", "ReplicationInstanceClass"),
        ("engine-version", "EngineVersion"),
    ],
    modify: &[
        "AllocatedStorage",
        "ReplicationInstanceClass",
        "PreferredMaintenanceWindow",
        "MultiAZ",
        "EngineVersion",
        "AutoMinorVersionUpgrade",
        "NetworkType",
    ],
};

const ENDPOINT_MEMBERS: [&str; 31] = [
    "EndpointType",
    "EngineName",
    "Username",
    "ServerName",
    "Port",
    "DatabaseName",
    "ExtraConnectionAttributes",
    "KmsKeyId",
    "CertificateArn",
    "SslMode",
    "ServiceAccessRoleArn",
    "ExternalTableDefinition",
    "DynamoDbSettings",
    "S3Settings",
    "DmsTransferSettings",
    "MongoDbSettings",
    "KinesisSettings",
    "KafkaSettings",
    "ElasticsearchSettings",
    "NeptuneSettings",
    "RedshiftSettings",
    "PostgreSQLSettings",
    "MySQLSettings",
    "OracleSettings",
    "SybaseSettings",
    "MicrosoftSQLServerSettings",
    "IBMDb2Settings",
    "DocDbSettings",
    "RedisSettings",
    "GcpMySQLSettings",
    "TimestreamSettings",
];

const ENDPOINT: Kind = Kind {
    key: "endpoint",
    arn: "endpoint",
    id: "EndpointIdentifier",
    arn_member: "EndpointArn",
    one: "Endpoint",
    many: "Endpoints",
    filters: &[
        ("endpoint-arn", "EndpointArn"),
        ("endpoint-id", "EndpointIdentifier"),
        ("endpoint-type", "EndpointType"),
        ("engine-name", "EngineName"),
    ],
    modify: &ENDPOINT_MEMBERS,
};

const TASK: Kind = Kind {
    key: "task",
    arn: "task",
    id: "ReplicationTaskIdentifier",
    arn_member: "ReplicationTaskArn",
    one: "ReplicationTask",
    many: "ReplicationTasks",
    filters: &[
        ("replication-task-arn", "ReplicationTaskArn"),
        ("replication-task-id", "ReplicationTaskIdentifier"),
        ("migration-type", "MigrationType"),
        ("replication-instance-arn", "ReplicationInstanceArn"),
        ("endpoint-arn", "SourceEndpointArn"),
    ],
    modify: &[
        "MigrationType",
        "TableMappings",
        "ReplicationTaskSettings",
        "CdcStartPosition",
        "CdcStopPosition",
        "TaskData",
    ],
};

const CONFIG: Kind = Kind {
    key: "replication-config",
    arn: "replication-config",
    id: "ReplicationConfigIdentifier",
    arn_member: "ReplicationConfigArn",
    one: "ReplicationConfig",
    many: "ReplicationConfigs",
    filters: &[
        ("replication-config-arn", "ReplicationConfigArn"),
        ("replication-config-id", "ReplicationConfigIdentifier"),
    ],
    modify: &[
        "ReplicationType",
        "TableMappings",
        "ReplicationSettings",
        "SupplementalSettings",
        "ComputeConfig",
        "SourceEndpointArn",
        "TargetEndpointArn",
    ],
};

const KINDS: [&Kind; 5] = [&GROUP, &INSTANCE, &ENDPOINT, &TASK, &CONFIG];

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterValueException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundFault")
}

fn in_use(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidResourceStateFault")
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

/// Identifiers are a letter then letters, digits and single hyphens, and are kept lower-case.
fn identifier(b: &Value, member: &str) -> Result<String, CloudError> {
    let id = required(b, member)?.to_ascii_lowercase();
    let good = id.len() <= 255
        && id.starts_with(|c: char| c.is_ascii_alphabetic())
        && !id.ends_with('-')
        && !id.contains("--")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    good.then_some(id)
        .ok_or_else(|| invalid(format!("{member} is not a valid identifier")))
}

fn json_document(b: &Value, member: &str) -> Result<(), CloudError> {
    match b[member].as_str() {
        Some(s) if serde_json::from_str::<Map<String, Value>>(s).is_err() => {
            Err(invalid(format!("{member} is not a JSON document")))
        }
        _ => Ok(()),
    }
}

/// Engine settings without the passwords in them.
fn without_passwords(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !k.ends_with("Password"))
                .map(|(k, v)| (k.clone(), without_passwords(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn hashed(password: &str) -> Result<Value, CloudError> {
    let hash = PasswordHash::new(password).map_err(|_| CloudError::internal("cannot hash"))?;
    serde_json::to_value(hash).map_err(|e| CloudError::internal(e.to_string()))
}

fn copy<'a>(from: &Value, to: &mut Value, members: impl IntoIterator<Item = &'a &'a str>) {
    for m in members {
        if !from[*m].is_null() {
            to[*m] = without_passwords(&from[*m]);
        }
    }
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

fn tags(given: &Value) -> Result<Map<String, Value>, CloudError> {
    let mut out = Map::new();
    for t in given.as_array().into_iter().flatten() {
        out.insert(required(t, "Key")?.into(), json!(text(&t["Value"])));
    }
    Ok(out)
}

/// A page of `items`; the marker is how many came before.
fn page(b: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let size = match &b["MaxRecords"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (20..=100).contains(n))
            .ok_or_else(|| invalid("MaxRecords must be from 20 to 100"))? as usize,
    };
    let start: usize = match b["Marker"].as_str() {
        None | Some("") => 0,
        Some(m) => m.parse().map_err(|_| invalid("Invalid Marker"))?,
    };
    let total = items.len();
    let taken: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let end = start + taken.len();
    let mut out = json!({ member: taken });
    if end < total {
        out["Marker"] = json!(end.to_string());
    }
    Ok(out)
}

struct Place {
    sb: SandboxId,
    /// `{account}/{region}`.
    prefix: String,
    region: String,
    arn: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            region: region.into(),
            arn: format!("arn:aws:dms:{region}:{account}"),
        }
    }
}

impl Dms {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    fn all(&self, p: &Place, kind: &Kind) -> Vec<(String, Value)> {
        self.records
            .list(&p.sb, &format!("{}/{}/", p.prefix, kind.key))
    }

    fn by_arn(&self, p: &Place, kind: &Kind, arn: &str) -> Result<(String, Value), CloudError> {
        self.all(p, kind)
            .into_iter()
            .find(|(_, r)| r[kind.arn_member] == arn)
            .ok_or_else(|| missing(format!("No {} with ARN {arn}", kind.one)))
    }

    fn by_id(&self, p: &Place, kind: &Kind, id: &str) -> Option<Value> {
        self.records
            .get(&p.sb, &format!("{}/{}/{id}", p.prefix, kind.key))
    }

    /// Stores a new resource with its ARN and tags.
    fn create(
        &self,
        p: &Place,
        kind: &Kind,
        id: &str,
        mut record: Value,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if self.by_id(p, kind, id).is_some() {
            return Err(
                CloudError::invalid(format!("{} {id} already exists", kind.one))
                    .with_code("ResourceAlreadyExistsFault"),
            );
        }
        let suffix = self
            .host
            .ids
            .pick_alphabet(26, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567");
        // A subnet group is named by its identifier; the others by a random one.
        let tail = if kind.key == GROUP.key { id } else { &suffix };
        record[kind.id] = json!(id);
        record[kind.arn_member] = json!(format!("{}:{}:{tail}", p.arn, kind.arn));
        record["_arn"] = record[kind.arn_member].clone();
        record["_tags"] = Value::Object(tags(&b["Tags"])?);
        self.records
            .put(&p.sb, &format!("{}/{}/{id}", p.prefix, kind.key), &record)?;
        Ok(json!({ kind.one: view(&record) }))
    }

    /// The subnets of a group, which must exist in EC2 and span two zones.
    fn subnets(&self, p: &Place, ids: &Value) -> Result<(String, Vec<Value>), CloudError> {
        let mut vpc = String::new();
        let mut zones = Vec::new();
        let mut out = Vec::new();
        for id in ids.as_array().into_iter().flatten().map(text) {
            let bad = |m: String| CloudError::invalid(m).with_code("InvalidSubnet");
            let subnet = self
                .crud
                .get(&p.sb, "subnet", &format!("{}/{id}", p.prefix))
                .ok_or_else(|| bad(format!("The subnet {id} does not exist")))?;
            let its_vpc = text(&subnet.body["VpcId"]);
            if !vpc.is_empty() && vpc != its_vpc {
                return Err(bad("The subnets are not all in one VPC".into()));
            }
            vpc = its_vpc.to_string();
            let zone = text(&subnet.body["AvailabilityZone"]).to_string();
            out.push(json!({
                "SubnetIdentifier": id,
                "SubnetAvailabilityZone": {"Name": zone},
                "SubnetStatus": "Active",
            }));
            zones.push(zone);
        }
        zones.sort();
        zones.dedup();
        if zones.len() < 2 {
            return Err(CloudError::invalid(
                "The subnet group must cover at least two Availability Zones",
            )
            .with_code("ReplicationSubnetGroupDoesNotCoverEnoughAZs"));
        }
        Ok((vpc, out))
    }

    fn create_instance(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let id = identifier(b, "ReplicationInstanceIdentifier")?;
        let class = required(b, "ReplicationInstanceClass")?;
        if !class.starts_with("dms.") {
            return Err(invalid(format!(
                "{class} is not a replication instance class"
            )));
        }
        let mut record = json!({
            "ReplicationInstanceStatus": "available",
            "AllocatedStorage": 50,
            "MultiAZ": false,
            "AutoMinorVersionUpgrade": true,
            "PubliclyAccessible": true,
            "EngineVersion": "3.5.4",
            "PreferredMaintenanceWindow": "sun:06:00-sun:06:30",
            "AvailabilityZone": format!("{}a", p.region),
            "InstanceCreateTime": self.now(),
        });
        copy(
            b,
            &mut record,
            INSTANCE
                .modify
                .iter()
                .chain(&["AvailabilityZone", "PubliclyAccessible", "KmsKeyId"]),
        );
        if let Some(group) = b["ReplicationSubnetGroupIdentifier"].as_str() {
            let found = self
                .by_id(p, &GROUP, &group.to_ascii_lowercase())
                .ok_or_else(|| missing(format!("No subnet group {group}")))?;
            record["ReplicationSubnetGroup"] = view(&found);
        }
        if record["ReplicationSubnetGroup"].is_null() {
            // An instance given no group is in the default one.
            record["ReplicationSubnetGroup"] = json!({
                "ReplicationSubnetGroupIdentifier": "default",
                "ReplicationSubnetGroupDescription": "default",
                "SubnetGroupStatus": "Complete",
                "Subnets": [],
            });
        }
        record["VpcSecurityGroups"] = security_groups(&b["VpcSecurityGroupIds"]);
        self.create(p, &INSTANCE, &id, record, b)
    }

    fn create_endpoint(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let id = identifier(b, "EndpointIdentifier")?;
        if !["source", "target"].contains(&required(b, "EndpointType")?) {
            return Err(invalid("EndpointType must be source or target"));
        }
        let engine = required(b, "EngineName")?;
        let mut record = json!({
            "Status": "active",
            "SslMode": "none",
            "EngineDisplayName": engine,
        });
        copy(b, &mut record, ENDPOINT_MEMBERS.iter());
        if let Some(password) = b["Password"].as_str() {
            record["_password"] = hashed(password)?;
        }
        self.create(p, &ENDPOINT, &id, record, b)
    }

    /// The source and target endpoints a task or configuration connects.
    fn endpoints(&self, p: &Place, b: &Value) -> Result<(), CloudError> {
        for (member, kind) in [
            ("SourceEndpointArn", "source"),
            ("TargetEndpointArn", "target"),
        ] {
            let arn = required(b, member)?;
            let (_, endpoint) = self.by_arn(p, &ENDPOINT, arn)?;
            if endpoint["EndpointType"] != kind {
                return Err(invalid(format!("{member} is not a {kind} endpoint")));
            }
        }
        Ok(())
    }

    fn migration(b: &Value, member: &str) -> Result<(), CloudError> {
        let kind = required(b, member)?;
        if !["full-load", "cdc", "full-load-and-cdc"].contains(&kind) {
            return Err(invalid(format!(
                "{member} must be full-load, cdc or full-load-and-cdc"
            )));
        }
        required(b, "TableMappings")?;
        json_document(b, "TableMappings")
    }

    fn create_task(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let id = identifier(b, "ReplicationTaskIdentifier")?;
        Self::migration(b, "MigrationType")?;
        json_document(b, "ReplicationTaskSettings")?;
        self.endpoints(p, b)?;
        self.by_arn(p, &INSTANCE, required(b, "ReplicationInstanceArn")?)?;
        let mut record = json!({
            "Status": "ready",
            "ReplicationTaskCreationDate": self.now(),
        });
        copy(
            b,
            &mut record,
            TASK.modify.iter().chain(&[
                "SourceEndpointArn",
                "TargetEndpointArn",
                "ReplicationInstanceArn",
            ]),
        );
        self.create(p, &TASK, &id, record, b)
    }

    fn create_config(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let id = identifier(b, "ReplicationConfigIdentifier")?;
        Self::migration(b, "ReplicationType")?;
        json_document(b, "ReplicationSettings")?;
        self.endpoints(p, b)?;
        if !b["ComputeConfig"].is_object() {
            return Err(invalid("ComputeConfig is required"));
        }
        let now = self.now();
        let mut record = json!({
            "ReplicationConfigCreateTime": now,
            "ReplicationConfigUpdateTime": now,
        });
        copy(b, &mut record, CONFIG.modify.iter());
        self.create(p, &CONFIG, &id, record, b)
    }

    fn create_group(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let id = identifier(b, "ReplicationSubnetGroupIdentifier")?;
        if id == "default" {
            return Err(invalid("The name default is reserved"));
        }
        let description = required(b, "ReplicationSubnetGroupDescription")?;
        let (vpc, subnets) = self.subnets(p, &b["SubnetIds"])?;
        let record = json!({
            "ReplicationSubnetGroupDescription": description,
            "VpcId": vpc,
            "Subnets": subnets,
            "SubnetGroupStatus": "Complete",
        });
        self.create(p, &GROUP, &id, record, b)
    }

    fn describe(&self, p: &Place, kind: &Kind, b: &Value) -> Result<Value, CloudError> {
        let mut found: Vec<Value> = self.all(p, kind).into_iter().map(|(_, r)| r).collect();
        let mut by_name = false;
        for filter in b["Filters"].as_array().into_iter().flatten() {
            let name = text(&filter["Name"]);
            let (_, member) = kind
                .filters
                .iter()
                .find(|(n, _)| *n == name)
                .ok_or_else(|| invalid(format!("Unsupported filter {name}")))?;
            let wanted: Vec<&str> = filter["Values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            by_name |= name.ends_with("-id") || name.ends_with("-arn");
            found.retain(|r| {
                wanted.contains(&text(&r[*member]))
                    || (name == "endpoint-arn" && wanted.contains(&text(&r["TargetEndpointArn"])))
            });
        }
        if found.is_empty() && by_name {
            return Err(missing(format!("No {} matched", kind.one)));
        }
        page(b, kind.many, found.iter().map(view).collect())
    }

    fn modify(&self, p: &Place, kind: &Kind, b: &Value) -> Result<Value, CloudError> {
        let (key, mut record) = if kind.key == GROUP.key {
            let id = required(b, kind.id)?.to_ascii_lowercase();
            let record = self
                .by_id(p, kind, &id)
                .ok_or_else(|| missing(format!("No subnet group {id}")))?;
            (format!("{}/{}/{id}", p.prefix, kind.key), record)
        } else {
            self.by_arn(p, kind, required(b, kind.arn_member)?)?
        };
        if !b[kind.id].is_null() && identifier(b, kind.id)? != text(&record[kind.id]) {
            return Err(invalid("MCLE does not rename resources"));
        }
        json_document(b, "TableMappings")?;
        json_document(b, "ReplicationTaskSettings")?;
        json_document(b, "ReplicationSettings")?;
        copy(b, &mut record, kind.modify.iter());
        if kind.key == GROUP.key && !b["SubnetIds"].is_null() {
            let (vpc, subnets) = self.subnets(p, &b["SubnetIds"])?;
            record["VpcId"] = json!(vpc);
            record["Subnets"] = json!(subnets);
        }
        if kind.key == INSTANCE.key && !b["VpcSecurityGroupIds"].is_null() {
            record["VpcSecurityGroups"] = security_groups(&b["VpcSecurityGroupIds"]);
        }
        if kind.key == ENDPOINT.key {
            if let Some(password) = b["Password"].as_str() {
                record["_password"] = hashed(password)?;
            }
        }
        if kind.key == CONFIG.key {
            self.endpoints(p, &record)?;
            record["ReplicationConfigUpdateTime"] = json!(self.now());
        }
        self.records.put(&p.sb, &key, &record)?;
        Ok(json!({ kind.one: view(&record) }))
    }

    /// Whether another resource still names this one.
    fn used(&self, p: &Place, kind: &Kind, record: &Value) -> bool {
        let arn = &record["_arn"];
        let any = |other: &Kind, member: &str, value: &Value| {
            self.all(p, other).iter().any(|(_, r)| r[member] == *value)
        };
        match kind.key {
            k if k == INSTANCE.key => any(&TASK, "ReplicationInstanceArn", arn),
            k if k == ENDPOINT.key => [&TASK, &CONFIG].iter().any(|other| {
                any(other, "SourceEndpointArn", arn) || any(other, "TargetEndpointArn", arn)
            }),
            k if k == GROUP.key => self
                .all(p, &INSTANCE)
                .iter()
                .any(|(_, r)| r["ReplicationSubnetGroup"][GROUP.id] == record[GROUP.id]),
            _ => false,
        }
    }

    fn delete(&self, p: &Place, kind: &Kind, b: &Value) -> Result<Value, CloudError> {
        let (key, mut record) = if kind.key == GROUP.key {
            let id = required(b, kind.id)?.to_ascii_lowercase();
            let record = self
                .by_id(p, kind, &id)
                .ok_or_else(|| missing(format!("No subnet group {id}")))?;
            (format!("{}/{}/{id}", p.prefix, kind.key), record)
        } else {
            self.by_arn(p, kind, required(b, kind.arn_member)?)?
        };
        if self.used(p, kind, &record) {
            return Err(in_use(format!("The {} is still in use", kind.one)));
        }
        self.records.delete(&p.sb, &key);
        for status in ["ReplicationInstanceStatus", "Status"] {
            if !record[status].is_null() {
                record[status] = json!("deleting");
            }
        }
        Ok(if kind.key == GROUP.key {
            json!({})
        } else {
            json!({ kind.one: view(&record) })
        })
    }

    /// The resource an ARN names, of any kind.
    fn tagged(&self, p: &Place, arn: &str) -> Result<(String, Value), CloudError> {
        // A client that does not know its account leaves it out of an ARN it composes.
        let full = match arn.split_once("::") {
            Some((_, rest)) => format!("{}:{rest}", p.arn),
            None => arn.to_string(),
        };
        KINDS
            .iter()
            .flat_map(|k| self.all(p, k))
            .find(|(_, r)| r["_arn"] == full.as_str())
            .ok_or_else(|| missing(format!("No resource with ARN {arn}")))
    }

    fn call(&self, p: &Place, op: &str, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(match op {
            "CreateReplicationSubnetGroup" => self.create_group(p, b)?,
            "DescribeReplicationSubnetGroups" => self.describe(p, &GROUP, b)?,
            "ModifyReplicationSubnetGroup" => self.modify(p, &GROUP, b)?,
            "DeleteReplicationSubnetGroup" => self.delete(p, &GROUP, b)?,
            "CreateReplicationInstance" => self.create_instance(p, b)?,
            "DescribeReplicationInstances" => self.describe(p, &INSTANCE, b)?,
            "ModifyReplicationInstance" => self.modify(p, &INSTANCE, b)?,
            "DeleteReplicationInstance" => self.delete(p, &INSTANCE, b)?,
            "CreateEndpoint" => self.create_endpoint(p, b)?,
            "DescribeEndpoints" => self.describe(p, &ENDPOINT, b)?,
            "ModifyEndpoint" => self.modify(p, &ENDPOINT, b)?,
            "DeleteEndpoint" => self.delete(p, &ENDPOINT, b)?,
            "CreateReplicationTask" => self.create_task(p, b)?,
            "DescribeReplicationTasks" => self.describe(p, &TASK, b)?,
            "ModifyReplicationTask" => self.modify(p, &TASK, b)?,
            "DeleteReplicationTask" => self.delete(p, &TASK, b)?,
            "CreateReplicationConfig" => self.create_config(p, b)?,
            "DescribeReplicationConfigs" => self.describe(p, &CONFIG, b)?,
            "ModifyReplicationConfig" => self.modify(p, &CONFIG, b)?,
            "DeleteReplicationConfig" => self.delete(p, &CONFIG, b)?,
            // Each configuration has one replication, which has never run.
            "DescribeReplications" => {
                let replications: Vec<Value> = self
                    .all(p, &CONFIG)
                    .into_iter()
                    .map(|(_, c)| {
                        json!({
                            "ReplicationConfigIdentifier": c["ReplicationConfigIdentifier"],
                            "ReplicationConfigArn": c["ReplicationConfigArn"],
                            "SourceEndpointArn": c["SourceEndpointArn"],
                            "TargetEndpointArn": c["TargetEndpointArn"],
                            "ReplicationType": c["ReplicationType"],
                            "Status": "created",
                        })
                    })
                    .filter(|r| {
                        b["Filters"].as_array().into_iter().flatten().all(|f| {
                            let member = match text(&f["Name"]) {
                                "replication-config-arn" => "ReplicationConfigArn",
                                "replication-config-id" => "ReplicationConfigIdentifier",
                                _ => return false,
                            };
                            f["Values"]
                                .as_array()
                                .is_some_and(|v| v.contains(&r[member]))
                        })
                    })
                    .collect();
                page(b, "Replications", replications)?
            }
            "DescribeTableStatistics" => {
                let arn = required(b, "ReplicationTaskArn")?;
                self.by_arn(p, &TASK, arn)?;
                json!({"ReplicationTaskArn": arn, "TableStatistics": []})
            }
            "DescribeReplicationTableStatistics" => {
                let arn = required(b, "ReplicationConfigArn")?;
                self.by_arn(p, &CONFIG, arn)?;
                json!({"ReplicationConfigArn": arn, "ReplicationTableStatistics": []})
            }
            // Nothing has tested a connection.
            "DescribeConnections" => json!({ "Connections": [] }),
            "AddTagsToResource" | "RemoveTagsFromResource" => {
                let (key, mut record) = self.tagged(p, required(b, "ResourceArn")?)?;
                let mut current = record["_tags"].as_object().cloned().unwrap_or_default();
                current.extend(tags(&b["Tags"])?);
                for k in b["TagKeys"].as_array().into_iter().flatten().map(text) {
                    current.remove(k);
                }
                record["_tags"] = Value::Object(current);
                self.records.put(&p.sb, &key, &record)?;
                json!({})
            }
            "ListTagsForResource" => {
                let mut arns: Vec<&str> = b["ResourceArnList"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(text)
                    .collect();
                let listed = !arns.is_empty();
                arns.extend(b["ResourceArn"].as_str());
                if arns.is_empty() {
                    return Err(invalid("ResourceArn or ResourceArnList is required"));
                }
                let mut out = Vec::new();
                for arn in arns {
                    let (_, record) = self.tagged(p, arn)?;
                    for (k, v) in record["_tags"].as_object().into_iter().flatten() {
                        let mut tag = json!({"Key": k, "Value": v});
                        if listed {
                            tag["ResourceArn"] = json!(arn);
                        }
                        out.push(tag);
                    }
                }
                json!({ "TagList": out })
            }
            other => return Err(CloudError::not_implemented("dms", other)),
        })
    }
}

fn security_groups(ids: &Value) -> Value {
    ids.as_array()
        .into_iter()
        .flatten()
        .map(|id| json!({"VpcSecurityGroupId": id, "Status": "active"}))
        .collect()
}

#[async_trait::async_trait]
impl ServiceFacade for Dms {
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
        if let Some(role) = input.body["ServiceAccessRoleArn"].as_str() {
            targets::pass_role(&self.host, ctx, role, "dms.amazonaws.com").await?;
        }
        self.call(&Place::of(ctx), meta.name, &input.body)
            .map(OpOutput::json)
    }
}
