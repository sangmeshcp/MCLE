#![forbid(unsafe_code)]
//! Amazon MemoryDB: clusters, subnet and parameter groups, users and ACLs. With a server
//! backend each cluster gets a Valkey or Redis node in cluster mode (`--sidecars`) or the
//! user's server (`MCLE_EXTERNAL_REDIS_URL`), and on a node of its own the logins of the
//! cluster's ACL.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, RedisUser, Spec};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, MutexGuard};

const CLUSTER: &str = "memorydb-cluster";
const USER: &str = "memorydb-user";
const ACL: &str = "memorydb-acl";
const SUBNET_GROUP: &str = "memorydb-subnetgroup";
const PARAMETER_GROUP: &str = "memorydb-parametergroup";
/// EC2's subnet records, read to report a subnet group's VPC.
const EC2_SUBNET: &str = "subnet";
const OPEN_ACL: &str = "open-access";
/// The service's quotas; shard and node lists are built from these numbers.
const MAX_SHARDS: u64 = 500;
const MAX_REPLICAS: u64 = 5;
const MAX_NAME: usize = 40;
const VERSIONS: [(&str, &str, &str); 5] = [
    ("redis", "6.2", "memorydb_redis6"),
    ("redis", "7.0", "memorydb_redis7"),
    ("redis", "7.1", "memorydb_redis7"),
    ("valkey", "7.2", "memorydb_valkey7"),
    ("valkey", "7.3", "memorydb_valkey7"),
];
const PARAMETERS: [(&str, &str, &str); 4] = [
    ("maxmemory-policy", "noeviction", "string"),
    ("notify-keyspace-events", "", "string"),
    ("timeout", "0", "integer"),
    ("activedefrag", "no", "string"),
];

fn fault(code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    let kind = match status {
        404 => ErrorKind::NotFound,
        _ => ErrorKind::InvalidArgument,
    };
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    fault("InvalidParameterValueException", 400, msg)
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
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

fn not_found(ty: &str, name: &str) -> CloudError {
    let code = match ty {
        CLUSTER => "ClusterNotFoundFault",
        USER => "UserNotFoundFault",
        ACL => "ACLNotFoundFault",
        SUBNET_GROUP => "SubnetGroupNotFoundFault",
        _ => "ParameterGroupNotFoundFault",
    };
    fault(code, 404, format!("{name} not found."))
}

fn exists(ty: &str, name: &str) -> CloudError {
    let code = match ty {
        CLUSTER => "ClusterAlreadyExistsFault",
        USER => "UserAlreadyExistsFault",
        ACL => "ACLAlreadyExistsFault",
        SUBNET_GROUP => "SubnetGroupAlreadyExistsFault",
        _ => "ParameterGroupAlreadyExistsFault",
    };
    fault(code, 400, format!("{name} already exists."))
}

fn arn_kind(ty: &str) -> &str {
    ty.strip_prefix("memorydb-").unwrap_or(ty)
}

fn check_name(name: &str) -> Result<(), CloudError> {
    let ok = (1..=MAX_NAME).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "{name:?} must be up to {MAX_NAME} letters, numbers or hyphens, starting with a \
             letter."
        )))
    }
}

/// The words of an access string. Passwords belong to the authentication mode.
fn access_words(access: &str) -> Result<Vec<String>, CloudError> {
    let words: Vec<String> = access.split_whitespace().map(str::to_string).collect();
    let password = |w: &String| {
        w.starts_with(['>', '<', '#', '!'])
            || w.eq_ignore_ascii_case("nopass")
            || w.eq_ignore_ascii_case("resetpass")
    };
    if words.is_empty() || words.len() > 100 || words.iter().any(password) {
        return Err(invalid("The access string is not valid."));
    }
    Ok(words)
}

/// The `default` user belongs to `open-access` alone.
fn no_default(users: &[String]) -> Result<(), CloudError> {
    if users.iter().any(|u| u == "default") {
        return Err(invalid("The default user cannot be added to an ACL."));
    }
    Ok(())
}

/// `(authentication as reported, password hashes)`.
fn authentication(mode: &Value) -> Result<(Value, Vec<String>), CloudError> {
    let passwords = strings(&mode["Passwords"]);
    match str_of(mode, "Type") {
        "iam" if passwords.is_empty() => Ok((json!({"Type": "iam"}), vec![])),
        "password"
            if (1..=2).contains(&passwords.len())
                && passwords.iter().all(|p| (16..=128).contains(&p.len())) =>
        {
            let hashes = passwords
                .iter()
                .map(|p| {
                    Sha256::digest(p.as_bytes())
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect()
                })
                .collect();
            Ok((
                json!({"Type": "password", "PasswordCount": passwords.len()}),
                hashes,
            ))
        }
        _ => Err(invalid(
            "AuthenticationMode needs Type password with one or two passwords of 16 to 128 \
             characters, or Type iam.",
        )),
    }
}

struct MemoryDbState {
    crud: CrudEngine,
    host: Host,
    /// Serialises read-modify-write of records.
    changes: Mutex<()>,
}

pub struct MemoryDb(Arc<MemoryDbState>);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(MemoryDb(Arc::new(MemoryDbState {
        crud: CrudEngine::new(host),
        host: host.clone(),
        changes: Mutex::new(()),
    })))
}

impl MemoryDbState {
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.changes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn arn(ctx: &RequestContext, ty: &str, name: &str) -> String {
        let (account, region) = account_region(ctx);
        format!(
            "arn:aws:memorydb:{region}:{account}:{}/{name}",
            arn_kind(ty)
        )
    }

    /// The user, ACL and parameter groups every account has.
    fn built_in(ctx: &RequestContext, ty: &str, name: &str) -> Option<Value> {
        let arn = Self::arn(ctx, ty, name);
        match (ty, name) {
            (USER, "default") => Some(json!({
                "Name": name, "Status": "active", "AccessString": "on ~* &* +@all",
                "Authentication": {"Type": "no-password"}, "MinimumEngineVersion": "6.0",
                "ARN": arn,
            })),
            (ACL, OPEN_ACL) => Some(json!({
                "Name": name, "Status": "active", "UserNames": ["default"],
                "MinimumEngineVersion": "6.2", "ARN": arn,
            })),
            (PARAMETER_GROUP, _) => {
                let family = VERSIONS
                    .iter()
                    .find(|v| format!("default.{}", v.2.replace('_', "-")) == name)?
                    .2;
                Some(json!({
                    "Name": name, "Family": family,
                    "Description": format!("Default parameter group for {family}"), "ARN": arn,
                }))
            }
            _ => None,
        }
    }

    fn record(&self, ctx: &RequestContext, ty: &str, name: &str) -> Option<CrudRecord> {
        let id = format!("{}/{name}", parent(ctx));
        self.crud.get(&ctx.sandbox, ty, &id)
    }

    fn body(&self, ctx: &RequestContext, ty: &str, name: &str) -> Result<Value, CloudError> {
        self.record(ctx, ty, name)
            .map(|r| r.body)
            .or_else(|| Self::built_in(ctx, ty, name))
            .ok_or_else(|| not_found(ty, name))
    }

    /// A record that can be changed: built-ins cannot.
    fn own(&self, ctx: &RequestContext, ty: &str, name: &str) -> Result<CrudRecord, CloudError> {
        match self.record(ctx, ty, name) {
            Some(r) => Ok(r),
            None if Self::built_in(ctx, ty, name).is_some() => {
                Err(invalid(format!("{name} cannot be modified or deleted.")))
            }
            None => Err(not_found(ty, name)),
        }
    }

    fn all(&self, ctx: &RequestContext, ty: &str) -> Vec<Value> {
        let here = format!("{}/", parent(ctx));
        let mut records: Vec<CrudRecord> = self
            .crud
            .list(&ctx.sandbox, ty, "")
            .into_iter()
            .filter(|r| r.id.starts_with(&here))
            .collect();
        records.sort_by(|a, b| a.id.cmp(&b.id));
        records.into_iter().map(|r| r.body).collect()
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        name: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        if Self::built_in(ctx, ty, name).is_some() {
            return Err(exists(ty, name));
        }
        let t = CrudTarget {
            id: format!("{}/{name}", parent(ctx)),
            name: name.to_string(),
            parent: parent(ctx),
        };
        match self.crud.create(&ctx.sandbox, ty, &t, body)? {
            Some(_) => Ok(()),
            None => Err(exists(ty, name)),
        }
    }

    fn replace(&self, sb: &SandboxId, record: CrudRecord, body: Value) -> Result<(), CloudError> {
        self.crud.replace(sb, record, body)?;
        Ok(())
    }

    fn remove(&self, ctx: &RequestContext, ty: &str, name: &str) {
        let id = format!("{}/{name}", parent(ctx));
        self.crud.delete(&ctx.sandbox, ty, &id);
    }

    fn user(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let mut user = self.body(ctx, USER, name)?;
        let mut acls: Vec<String> = self
            .all(ctx, ACL)
            .iter()
            .filter(|a| strings(&a["UserNames"]).iter().any(|u| u == name))
            .map(|a| str_of(a, "Name").to_string())
            .collect();
        if name == "default" {
            acls.push(OPEN_ACL.into());
        }
        user["ACLNames"] = json!(acls);
        Ok(public(user))
    }

    fn acl(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let mut acl = self.body(ctx, ACL, name)?;
        acl["Clusters"] = json!(self
            .all(ctx, CLUSTER)
            .iter()
            .filter(|c| c["ACLName"] == name)
            .map(|c| c["Name"].clone())
            .collect::<Vec<_>>());
        Ok(public(acl))
    }

    /// The logins a cluster's ACL calls for, and whether anyone may use the server without one.
    fn logins(&self, sb: &SandboxId, cluster: &Value) -> (Vec<RedisUser>, bool) {
        let acl = str_of(cluster, "ACLName");
        if acl == OPEN_ACL {
            return (vec![], true);
        }
        let arn = str_of(cluster, "ARN");
        let mut parts = arn.split(':').skip(3);
        let parent = format!(
            "{1}/{0}",
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default()
        );
        let record = |ty: &str, name: &str| {
            self.crud
                .get(sb, ty, &format!("{parent}/{name}"))
                .map(|r| r.body)
        };
        let users = record(ACL, acl)
            .map(|a| strings(&a["UserNames"]))
            .unwrap_or_default()
            .iter()
            .filter_map(|name| {
                let user = record(USER, name)?;
                Some(RedisUser {
                    name: name.clone(),
                    password_hashes: strings(&user["_hashes"]),
                    access: access_words(str_of(&user, "AccessString")).ok()?,
                })
            })
            .collect();
        (users, false)
    }

    /// Makes a cluster's server accept the logins of its ACL.
    async fn apply(&self, sb: &SandboxId, cluster: &Value) -> Result<(), CloudError> {
        let key = str_of(cluster, "_server");
        if key.is_empty() {
            return Ok(());
        }
        let (users, open) = self.logins(sb, cluster);
        DbServers::of(&self.host)
            .set_redis_users(key, &users, open)
            .await
            .map_err(|e| {
                CloudError::internal(format!(
                    "MCLE could not set the users of cluster {}: {e}",
                    str_of(cluster, "Name")
                ))
            })
    }

    async fn apply_acls(&self, ctx: &RequestContext, acls: &[String]) -> Result<(), CloudError> {
        for cluster in self.all(ctx, CLUSTER) {
            if acls.iter().any(|a| cluster["ACLName"] == a.as_str()) {
                self.apply(&ctx.sandbox, &cluster).await?;
            }
        }
        Ok(())
    }

    fn acls_of(&self, ctx: &RequestContext, user: &str) -> Vec<String> {
        self.all(ctx, ACL)
            .iter()
            .filter(|a| strings(&a["UserNames"]).iter().any(|u| u == user))
            .map(|a| str_of(a, "Name").to_string())
            .collect()
    }

    /// The server a cluster record asks for, its endpoint written into the record.
    async fn start(&self, body: &mut Value) -> Result<(), String> {
        let key = str_of(body, "_server").to_string();
        // Valkey 7.2 serves every version: a node can be told the port clients reach it on only
        // from 7.0, and 7.x clients and commands cover 6.2.
        let spec = Spec::new(Engine::Redis).version("7").cluster_mode();
        if let Some(server) = DbServers::of(&self.host).ensure(&key, &spec).await? {
            body["_local"] = json!({"Address": server.host, "Port": server.port});
        }
        Ok(())
    }

    fn watch(self: &Arc<Self>, sb: &SandboxId, id: &str, token: &str, key: &str) {
        let (state, sb, id, token) = (self.clone(), sb.clone(), id.to_string(), token.to_string());
        DbServers::of(&self.host).release_when(key.to_string(), move || {
            state
                .crud
                .get(&sb, CLUSTER, &id)
                .is_some_and(|r| r.body["_token"] == token.as_str())
        });
    }

    /// A cluster as `DescribeClusters` reports it.
    fn view(cluster: &Value, details: bool) -> Value {
        let mut out = public(cluster.clone());
        let name = str_of(cluster, "Name");
        let arn = str_of(cluster, "ARN");
        let region = arn.split(':').nth(3).unwrap_or_default();
        let id = str_of(cluster, "_token");
        let port = cluster["_port"].as_u64().unwrap_or(6379);
        let local = cluster.get("_local");
        let endpoint = |label: String| {
            local.cloned().unwrap_or_else(|| {
                json!({
                    "Address": format!("{label}.{name}.{id}.memorydb.{region}.amazonaws.com"),
                    "Port": port,
                })
            })
        };
        out["ClusterEndpoint"] = endpoint("clustercfg".into());
        if !details {
            return out;
        }
        let shards = cluster["NumberOfShards"].as_u64().unwrap_or(1);
        let replicas = cluster["_replicas"].as_u64().unwrap_or(1);
        let slots = |n: u64| n * 16384 / shards.max(1);
        out["Shards"] = (0..shards)
            .map(|s| {
                let shard = format!("{:04}", s + 1);
                let nodes: Vec<Value> = (0..=replicas)
                    .map(|r| {
                        let node = format!("{name}-{shard}-{:03}", r + 1);
                        json!({
                            "Name": node,
                            "Status": "available",
                            "AvailabilityZone": format!("{region}{}", if r % 2 == 0 { 'a' } else { 'b' }),
                            "Endpoint": endpoint(node.clone()),
                        })
                    })
                    .collect();
                json!({
                    "Name": shard,
                    "Status": "available",
                    "Slots": format!("{}-{}", slots(s), slots(s + 1) - 1),
                    "NumberOfNodes": nodes.len(),
                    "Nodes": nodes,
                })
            })
            .collect();
        out
    }

    fn references(&self, ctx: &RequestContext, b: &Value) -> Result<(), CloudError> {
        for (field, ty) in [
            ("ACLName", ACL),
            ("ParameterGroupName", PARAMETER_GROUP),
            ("SubnetGroupName", SUBNET_GROUP),
        ] {
            if let Some(name) = b.get(field).and_then(Value::as_str) {
                self.body(ctx, ty, name)?;
            }
        }
        Ok(())
    }

    async fn create_cluster(
        self: &Arc<Self>,
        ctx: &RequestContext,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "ClusterName").to_ascii_lowercase();
        check_name(&name)?;
        for required in ["NodeType", "ACLName"] {
            if str_of(b, required).is_empty() {
                return Err(invalid(format!("{required} is required.")));
            }
        }
        let engine = b.get("Engine").and_then(Value::as_str).unwrap_or("redis");
        let newest = if engine == "valkey" { "7.3" } else { "7.1" };
        let version = b
            .get("EngineVersion")
            .and_then(Value::as_str)
            .unwrap_or(newest);
        let Some(family) = VERSIONS
            .iter()
            .find(|v| v.0 == engine && v.1 == version)
            .map(|v| v.2)
        else {
            return Err(invalid(format!("{engine} {version} is not supported.")));
        };
        let count = |k: &str, default: u64, max: u64| match b.get(k).filter(|v| !v.is_null()) {
            None => Ok(default),
            Some(v) => v
                .as_u64()
                .filter(|n| *n <= max)
                .ok_or_else(|| invalid(format!("{k} must be from 0 to {max}."))),
        };
        let shards = count("NumShards", 1, MAX_SHARDS)?.max(1);
        let replicas = count("NumReplicasPerShard", 1, MAX_REPLICAS)?;
        let port = count("Port", 6379, 65535)?;
        self.references(ctx, b)?;
        if self.record(ctx, CLUSTER, &name).is_some() {
            return Err(exists(CLUSTER, &name));
        }
        let parameters = b
            .get("ParameterGroupName")
            .and_then(Value::as_str)
            .map_or_else(
                || format!("default.{}", family.replace('_', "-")),
                str::to_string,
            );
        let token = self.host.ids.alnum(6).to_ascii_lowercase();
        let mut body = json!({
            "Name": name,
            "Status": "available",
            "ARN": Self::arn(ctx, CLUSTER, &name),
            "NodeType": b["NodeType"],
            "Engine": engine,
            "EngineVersion": version,
            "EnginePatchVersion": format!("{version}.0"),
            "ACLName": b["ACLName"],
            "ParameterGroupName": parameters,
            "ParameterGroupStatus": "in-sync",
            "NumberOfShards": shards,
            "AvailabilityMode": if replicas > 0 { "multiaz" } else { "singleaz" },
            "TLSEnabled": b.get("TLSEnabled").and_then(Value::as_bool).unwrap_or(true),
            "AutoMinorVersionUpgrade": true,
            "SnapshotRetentionLimit": b.get("SnapshotRetentionLimit").cloned().unwrap_or(json!(0)),
            "MaintenanceWindow": b.get("MaintenanceWindow").cloned()
                .unwrap_or(json!("wed:08:00-wed:09:00")),
            "SnapshotWindow": b.get("SnapshotWindow").cloned().unwrap_or(json!("03:30-04:30")),
            "DataTiering": "false",
            "_token": token,
            "_replicas": replicas,
            "_port": port,
            "_tags": b.get("Tags").cloned().unwrap_or_else(|| json!([])),
        });
        for k in ["Description", "SubnetGroupName", "SnsTopicArn", "KmsKeyId"] {
            if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                body[k] = v.clone();
            }
        }
        if b.get("SnsTopicArn").is_some() {
            body["SnsTopicStatus"] = json!("active");
        }
        body["SecurityGroups"] = strings(&b["SecurityGroupIds"])
            .into_iter()
            .map(|id| json!({"SecurityGroupId": id, "Status": "active"}))
            .collect();
        let servers = DbServers::of(&self.host);
        let key = format!("{}/memorydb/{}/{name}/{token}", ctx.sandbox.0, parent(ctx));
        if servers.active(Engine::Redis) {
            body["_server"] = json!(key);
            self.start(&mut body).await.map_err(CloudError::internal)?;
            if let Err(e) = self.apply(&ctx.sandbox, &body).await {
                servers.release(&key).await;
                return Err(e);
            }
        }
        let stored = {
            let _guard = self.lock();
            self.insert(ctx, CLUSTER, &name, body.clone())
        };
        if let Err(e) = stored {
            servers.release(&key).await;
            return Err(e);
        }
        self.watch(
            &ctx.sandbox,
            &format!("{}/{name}", parent(ctx)),
            &token,
            &key,
        );
        Ok(json!({"Cluster": Self::view(&body, true)}))
    }

    async fn update_cluster(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "ClusterName");
        self.references(ctx, b)?;
        let body = {
            let _guard = self.lock();
            let record = self.own(ctx, CLUSTER, name)?;
            let mut body = record.body.clone();
            for k in [
                "Description",
                "SubnetGroupName",
                "MaintenanceWindow",
                "SnsTopicArn",
                "SnsTopicStatus",
                "ParameterGroupName",
                "SnapshotWindow",
                "SnapshotRetentionLimit",
                "NodeType",
                "Engine",
                "EngineVersion",
                "ACLName",
            ] {
                if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                    body[k] = v.clone();
                }
            }
            if let Some(groups) = b.get("SecurityGroupIds").filter(|v| !v.is_null()) {
                body["SecurityGroups"] = strings(groups)
                    .into_iter()
                    .map(|id| json!({"SecurityGroupId": id, "Status": "active"}))
                    .collect();
            }
            for (field, key, to, max) in [
                (
                    "ShardConfiguration",
                    "ShardCount",
                    "NumberOfShards",
                    MAX_SHARDS,
                ),
                (
                    "ReplicaConfiguration",
                    "ReplicaCount",
                    "_replicas",
                    MAX_REPLICAS,
                ),
            ] {
                if let Some(v) = b.get(field).and_then(|c| c.get(key)) {
                    let n = v
                        .as_u64()
                        .filter(|n| *n <= max && (*n > 0 || to == "_replicas"))
                        .ok_or_else(|| invalid(format!("{key} must be at most {max}.")))?;
                    body[to] = json!(n);
                }
            }
            self.replace(&ctx.sandbox, record, body.clone())?;
            body
        };
        if b.get("ACLName").is_some() {
            self.apply(&ctx.sandbox, &body).await?;
        }
        Ok(json!({"Cluster": Self::view(&body, true)}))
    }

    async fn clusters(
        self: &Arc<Self>,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "ClusterName");
        match op {
            "CreateCluster" => self.create_cluster(ctx, b).await,
            "UpdateCluster" => self.update_cluster(ctx, b).await,
            "DeleteCluster" => {
                let body = {
                    let _guard = self.lock();
                    let body = self.own(ctx, CLUSTER, name)?.body;
                    self.remove(ctx, CLUSTER, name);
                    body
                };
                DbServers::of(&self.host)
                    .release(str_of(&body, "_server"))
                    .await;
                let mut gone = Self::view(&body, true);
                gone["Status"] = json!("deleting");
                Ok(json!({"Cluster": gone}))
            }
            _ => {
                let details = b.get("ShowShardDetails") == Some(&json!(true));
                let list = if name.is_empty() {
                    self.all(ctx, CLUSTER)
                } else {
                    vec![self.body(ctx, CLUSTER, name)?]
                };
                let list: Vec<Value> = list.iter().map(|c| Self::view(c, details)).collect();
                Ok(json!({"Clusters": list}))
            }
        }
    }

    async fn users(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "UserName");
        match op {
            "CreateUser" => {
                check_name(name)?;
                if name == "mcle-admin" {
                    return Err(invalid("The user name mcle-admin is reserved."));
                }
                let access = str_of(b, "AccessString");
                access_words(access)?;
                let (auth, hashes) = authentication(&b["AuthenticationMode"])?;
                let body = json!({
                    "Name": name,
                    "Status": "active",
                    "AccessString": access,
                    "Authentication": auth,
                    "MinimumEngineVersion": "6.2",
                    "ARN": Self::arn(ctx, USER, name),
                    "_hashes": hashes,
                    "_tags": b.get("Tags").cloned().unwrap_or_else(|| json!([])),
                });
                {
                    let _guard = self.lock();
                    self.insert(ctx, USER, name, body)?;
                }
                Ok(json!({"User": self.user(ctx, name)?}))
            }
            "UpdateUser" => {
                {
                    let _guard = self.lock();
                    let record = self.own(ctx, USER, name)?;
                    let mut body = record.body.clone();
                    if let Some(access) = b.get("AccessString").and_then(Value::as_str) {
                        access_words(access)?;
                        body["AccessString"] = json!(access);
                    }
                    if let Some(mode) = b.get("AuthenticationMode") {
                        let (auth, hashes) = authentication(mode)?;
                        body["Authentication"] = auth;
                        body["_hashes"] = json!(hashes);
                    }
                    self.replace(&ctx.sandbox, record, body)?;
                }
                self.apply_acls(ctx, &self.acls_of(ctx, name)).await?;
                Ok(json!({"User": self.user(ctx, name)?}))
            }
            "DeleteUser" => {
                let out = self.user(ctx, name)?;
                let acls = self.acls_of(ctx, name);
                {
                    let _guard = self.lock();
                    self.own(ctx, USER, name)?;
                    self.remove(ctx, USER, name);
                    for acl in &acls {
                        if let Some(record) = self.record(ctx, ACL, acl) {
                            let mut body = record.body.clone();
                            let mut users = strings(&body["UserNames"]);
                            users.retain(|u| u != name);
                            body["UserNames"] = json!(users);
                            self.replace(&ctx.sandbox, record, body)?;
                        }
                    }
                }
                self.apply_acls(ctx, &acls).await?;
                Ok(json!({"User": out}))
            }
            _ => {
                let names = if name.is_empty() {
                    let mut all = vec!["default".to_string()];
                    all.extend(
                        self.all(ctx, USER)
                            .iter()
                            .map(|u| str_of(u, "Name").to_string()),
                    );
                    all
                } else {
                    vec![name.to_string()]
                };
                let users: Vec<Value> = names
                    .iter()
                    .map(|n| self.user(ctx, n))
                    .collect::<Result<_, _>>()?;
                Ok(json!({"Users": users}))
            }
        }
    }

    async fn access_lists(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "ACLName");
        let known = |users: &[String]| {
            users
                .iter()
                .try_for_each(|u| self.body(ctx, USER, u).map(|_| ()))
        };
        match op {
            "CreateACL" => {
                check_name(name)?;
                let users = strings(&b["UserNames"]);
                no_default(&users)?;
                known(&users)?;
                let body = json!({
                    "Name": name,
                    "Status": "active",
                    "UserNames": users,
                    "MinimumEngineVersion": "6.2",
                    "ARN": Self::arn(ctx, ACL, name),
                    "_tags": b.get("Tags").cloned().unwrap_or_else(|| json!([])),
                });
                {
                    let _guard = self.lock();
                    self.insert(ctx, ACL, name, body)?;
                }
                Ok(json!({"ACL": self.acl(ctx, name)?}))
            }
            "UpdateACL" => {
                let (add, remove) = (
                    strings(&b["UserNamesToAdd"]),
                    strings(&b["UserNamesToRemove"]),
                );
                no_default(&add)?;
                known(&add)?;
                {
                    let _guard = self.lock();
                    let record = self.own(ctx, ACL, name)?;
                    let mut body = record.body.clone();
                    let mut users = strings(&body["UserNames"]);
                    if let Some(u) = add.iter().find(|u| users.contains(u)) {
                        return Err(fault(
                            "DuplicateUserNameFault",
                            400,
                            format!("{u} is already in the ACL."),
                        ));
                    }
                    users.retain(|u| !remove.contains(u));
                    users.extend(add);
                    body["UserNames"] = json!(users);
                    self.replace(&ctx.sandbox, record, body)?;
                }
                self.apply_acls(ctx, &[name.to_string()]).await?;
                Ok(json!({"ACL": self.acl(ctx, name)?}))
            }
            "DeleteACL" => {
                let out = self.acl(ctx, name)?;
                let _guard = self.lock();
                self.own(ctx, ACL, name)?;
                if out["Clusters"] != json!([]) {
                    return Err(fault(
                        "InvalidACLStateFault",
                        400,
                        format!("ACL {name} is in use by a cluster."),
                    ));
                }
                self.remove(ctx, ACL, name);
                Ok(json!({"ACL": out}))
            }
            _ => {
                let names = if name.is_empty() {
                    let mut all = vec![OPEN_ACL.to_string()];
                    all.extend(
                        self.all(ctx, ACL)
                            .iter()
                            .map(|a| str_of(a, "Name").to_string()),
                    );
                    all
                } else {
                    vec![name.to_string()]
                };
                let acls: Vec<Value> = names
                    .iter()
                    .map(|n| self.acl(ctx, n))
                    .collect::<Result<_, _>>()?;
                Ok(json!({"ACLs": acls}))
            }
        }
    }

    fn subnets(&self, ctx: &RequestContext, ids: &[String], body: &mut Value) {
        let (_, region) = account_region(ctx);
        let mut vpc = json!("vpc-default");
        body["Subnets"] = ids
            .iter()
            .map(|id| {
                let record = self.record(ctx, EC2_SUBNET, id);
                if let Some(r) = &record {
                    vpc = r.body["VpcId"].clone();
                }
                let zone = record
                    .map(|r| r.body["AvailabilityZone"].clone())
                    .unwrap_or_else(|| json!(format!("{region}a")));
                json!({
                    "Identifier": id,
                    "AvailabilityZone": {"Name": zone},
                    "SupportedNetworkTypes": ["ipv4"],
                })
            })
            .collect();
        body["VpcId"] = vpc;
    }

    fn in_use(&self, ctx: &RequestContext, field: &str, name: &str) -> bool {
        self.all(ctx, CLUSTER).iter().any(|c| c[field] == name)
    }

    fn subnet_groups(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "SubnetGroupName");
        let _guard = self.lock();
        Ok(match op {
            "CreateSubnetGroup" => {
                check_name(name)?;
                let ids = strings(&b["SubnetIds"]);
                if ids.is_empty() {
                    return Err(invalid("SubnetIds is required."));
                }
                let mut body = json!({
                    "Name": name,
                    "Description": b.get("Description").cloned().unwrap_or_else(|| json!("")),
                    "ARN": Self::arn(ctx, SUBNET_GROUP, name),
                    "SupportedNetworkTypes": ["ipv4"],
                    "_tags": b.get("Tags").cloned().unwrap_or_else(|| json!([])),
                });
                self.subnets(ctx, &ids, &mut body);
                self.insert(ctx, SUBNET_GROUP, name, body.clone())?;
                json!({"SubnetGroup": public(body)})
            }
            "UpdateSubnetGroup" => {
                let record = self.own(ctx, SUBNET_GROUP, name)?;
                let mut body = record.body.clone();
                if let Some(d) = b.get("Description").filter(|v| !v.is_null()) {
                    body["Description"] = d.clone();
                }
                let ids = strings(&b["SubnetIds"]);
                if !ids.is_empty() {
                    self.subnets(ctx, &ids, &mut body);
                }
                self.replace(&ctx.sandbox, record, body.clone())?;
                json!({"SubnetGroup": public(body)})
            }
            "DeleteSubnetGroup" => {
                let body = self.own(ctx, SUBNET_GROUP, name)?.body;
                if self.in_use(ctx, "SubnetGroupName", name) {
                    return Err(fault(
                        "SubnetGroupInUseFault",
                        400,
                        format!("{name} is in use by a cluster."),
                    ));
                }
                self.remove(ctx, SUBNET_GROUP, name);
                json!({"SubnetGroup": public(body)})
            }
            _ => {
                let list = if name.is_empty() {
                    self.all(ctx, SUBNET_GROUP)
                } else {
                    vec![self.body(ctx, SUBNET_GROUP, name)?]
                };
                json!({"SubnetGroups": list.into_iter().map(public).collect::<Vec<_>>()})
            }
        })
    }

    fn parameter_groups(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let name = str_of(b, "ParameterGroupName");
        let _guard = self.lock();
        let changed = |op: &str| -> Result<Value, CloudError> {
            let record = self.own(ctx, PARAMETER_GROUP, name)?;
            let mut body = record.body.clone();
            let mut values: Map<String, Value> =
                body["_values"].as_object().cloned().unwrap_or_default();
            if op == "UpdateParameterGroup" {
                for p in b["ParameterNameValues"].as_array().into_iter().flatten() {
                    let parameter = str_of(p, "ParameterName");
                    if !PARAMETERS.iter().any(|d| d.0 == parameter) {
                        return Err(invalid(format!("Unknown parameter {parameter}.")));
                    }
                    values.insert(parameter.to_string(), p["ParameterValue"].clone());
                }
            } else if b.get("AllParameters") == Some(&json!(true)) {
                values.clear();
            } else {
                for n in strings(&b["ParameterNames"]) {
                    values.remove(&n);
                }
            }
            body["_values"] = Value::Object(values);
            self.replace(&ctx.sandbox, record, body.clone())?;
            Ok(json!({"ParameterGroup": public(body)}))
        };
        Ok(match op {
            "CreateParameterGroup" => {
                check_name(name)?;
                let family = str_of(b, "Family");
                if !VERSIONS.iter().any(|v| v.2 == family) {
                    return Err(invalid(format!("Unknown parameter group family {family}.")));
                }
                let body = json!({
                    "Name": name,
                    "Family": family,
                    "Description": b.get("Description").cloned().unwrap_or_else(|| json!("")),
                    "ARN": Self::arn(ctx, PARAMETER_GROUP, name),
                    "_tags": b.get("Tags").cloned().unwrap_or_else(|| json!([])),
                });
                self.insert(ctx, PARAMETER_GROUP, name, body.clone())?;
                json!({"ParameterGroup": public(body)})
            }
            "UpdateParameterGroup" | "ResetParameterGroup" => changed(op)?,
            "DeleteParameterGroup" => {
                let body = self.own(ctx, PARAMETER_GROUP, name)?.body;
                if self.in_use(ctx, "ParameterGroupName", name) {
                    return Err(fault(
                        "InvalidParameterGroupStateFault",
                        400,
                        format!("{name} is in use by a cluster."),
                    ));
                }
                self.remove(ctx, PARAMETER_GROUP, name);
                json!({"ParameterGroup": public(body)})
            }
            "DescribeParameters" => {
                let group = self.body(ctx, PARAMETER_GROUP, name)?;
                let list: Vec<Value> = PARAMETERS
                    .iter()
                    .map(|(parameter, default, kind)| {
                        let value = group["_values"]
                            .get(*parameter)
                            .cloned()
                            .unwrap_or_else(|| json!(default));
                        json!({"Name": parameter, "Value": value, "DataType": kind,
                               "MinimumEngineVersion": "6.2"})
                    })
                    .collect();
                json!({"Parameters": list})
            }
            _ => {
                let mut list = if name.is_empty() {
                    let mut all = self.all(ctx, PARAMETER_GROUP);
                    for (_, _, family) in VERSIONS {
                        let default = format!("default.{}", family.replace('_', "-"));
                        if !all.iter().any(|g| g["Name"] == default.as_str()) {
                            all.extend(Self::built_in(ctx, PARAMETER_GROUP, &default));
                        }
                    }
                    all
                } else {
                    vec![self.body(ctx, PARAMETER_GROUP, name)?]
                };
                for g in &mut list {
                    *g = public(g.take());
                }
                json!({"ParameterGroups": list})
            }
        })
    }

    fn tags(&self, ctx: &RequestContext, op: &str, b: &Value) -> Result<Value, CloudError> {
        let arn = str_of(b, "ResourceArn");
        let missing = || fault("InvalidARNFault", 400, format!("{arn} is not a resource."));
        let (kind, name) = arn
            .rsplit_once(':')
            .and_then(|(_, r)| r.split_once('/'))
            .ok_or_else(missing)?;
        let ty = [CLUSTER, USER, ACL, SUBNET_GROUP, PARAMETER_GROUP]
            .into_iter()
            .find(|t| arn_kind(t) == kind)
            .ok_or_else(missing)?;
        let _guard = self.lock();
        let record = self
            .record(ctx, ty, name)
            .filter(|r| r.body["ARN"] == arn)
            .ok_or_else(|| not_found(ty, name))?;
        let mut tags = record.body["_tags"].as_array().cloned().unwrap_or_default();
        match op {
            "ListTags" => return Ok(json!({"TagList": tags})),
            "TagResource" => {
                for tag in b["Tags"].as_array().into_iter().flatten() {
                    tags.retain(|t| t["Key"] != tag["Key"]);
                    tags.push(tag.clone());
                    if tags.len() > 50 {
                        return Err(fault(
                            "TagQuotaPerResourceExceeded",
                            400,
                            "A resource holds at most 50 tags.",
                        ));
                    }
                }
            }
            _ => {
                let gone = b["TagKeys"].as_array().cloned().unwrap_or_default();
                tags.retain(|t| !gone.contains(&t["Key"]));
            }
        }
        let mut body = record.body.clone();
        body["_tags"] = json!(tags);
        self.replace(&ctx.sandbox, record, body)?;
        Ok(json!({ "TagList": tags }))
    }

    async fn serve(
        self: &Arc<Self>,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        match op {
            "CreateCluster" | "DescribeClusters" | "UpdateCluster" | "DeleteCluster" => {
                self.clusters(ctx, op, b).await
            }
            "CreateUser" | "DescribeUsers" | "UpdateUser" | "DeleteUser" => {
                self.users(ctx, op, b).await
            }
            "CreateACL" | "DescribeACLs" | "UpdateACL" | "DeleteACL" => {
                self.access_lists(ctx, op, b).await
            }
            "CreateSubnetGroup"
            | "DescribeSubnetGroups"
            | "UpdateSubnetGroup"
            | "DeleteSubnetGroup" => self.subnet_groups(ctx, op, b),
            "CreateParameterGroup"
            | "DescribeParameterGroups"
            | "UpdateParameterGroup"
            | "ResetParameterGroup"
            | "DeleteParameterGroup"
            | "DescribeParameters" => self.parameter_groups(ctx, op, b),
            "TagResource" | "UntagResource" | "ListTags" => self.tags(ctx, op, b),
            "DescribeEngineVersions" => {
                let list: Vec<Value> = VERSIONS
                    .iter()
                    .filter(|v| {
                        b.get("Engine")
                            .and_then(Value::as_str)
                            .is_none_or(|e| e == v.0)
                    })
                    .filter(|v| {
                        b.get("EngineVersion")
                            .and_then(Value::as_str)
                            .is_none_or(|e| e == v.1)
                    })
                    .map(|(engine, version, family)| {
                        json!({"Engine": engine, "EngineVersion": version,
                               "EnginePatchVersion": format!("{version}.0"),
                               "ParameterGroupFamily": family})
                    })
                    .collect();
                Ok(json!({"EngineVersions": list}))
            }
            _ => Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for MemoryDb {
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
        Ok(OpOutput::json(
            self.0.serve(ctx, meta.name, &input.body).await?,
        ))
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        if !DbServers::of(&self.0.host).active(Engine::Redis) {
            return;
        }
        for sb in sandboxes {
            for record in self.0.crud.list(sb, CLUSTER, "") {
                if str_of(&record.body, "_server").is_empty() {
                    continue;
                }
                let (state, sb) = (self.0.clone(), sb.clone());
                tokio::spawn(async move {
                    let mut body = record.body.clone();
                    let (key, token) = (
                        str_of(&body, "_server").to_string(),
                        str_of(&body, "_token").to_string(),
                    );
                    // A cluster whose server does not start keeps its old endpoint.
                    if state.start(&mut body).await.is_err() {
                        return;
                    }
                    let _ = state.apply(&sb, &body).await;
                    let id = record.id.clone();
                    {
                        let _guard = state.lock();
                        let current = state
                            .crud
                            .get(&sb, CLUSTER, &id)
                            .filter(|r| r.body["_token"] == token.as_str());
                        if let Some(current) = current {
                            let mut updated = current.body.clone();
                            updated["_local"] = body["_local"].clone();
                            let _ = state.replace(&sb, current, updated);
                        }
                    }
                    state.watch(&sb, &id, &token, &key);
                });
            }
        }
    }
}
