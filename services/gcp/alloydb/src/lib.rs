#![forbid(unsafe_code)]
//! AlloyDB clusters, instances and users. A primary instance is backed by the engine's
//! PostgreSQL server, one per cluster.

#[allow(clippy::all)]
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_gcp::aip::{self, invalid, precondition, Kind, Records, Rules};
use mcle_cloud_gcp::query;
use mcle_engine_dbserver::{Control, DbServers, Engine, Spec};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const VERSIONS: [&str; 4] = ["POSTGRES_14", "POSTGRES_15", "POSTGRES_16", "POSTGRES_17"];

static CLUSTER: Kind = Kind {
    collection: "clusters",
    id_query: "clusterId",
    lro: Some("Cluster"),
    output_only: &["clusterType", "deleteTime", "reconciling", "state", "uid"],
    immutable: &["databaseVersion", "network", "networkConfig"],
    timestamps: true,
};

static INSTANCE: Kind = Kind {
    collection: "instances",
    id_query: "instanceId",
    lro: Some("Instance"),
    output_only: &[
        "ipAddress",
        "publicIpAddress",
        "reconciling",
        "state",
        "uid",
    ],
    immutable: &["instanceType"],
    timestamps: true,
};

static USER: Kind = Kind {
    collection: "users",
    id_query: "userId",
    lro: None,
    output_only: &[],
    immutable: &["userType"],
    timestamps: false,
};

pub struct AlloyDb {
    records: Records,
    /// The initial user of each cluster and its password, apart from the cluster so that no
    /// read returns them.
    logins: Store<Value>,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(AlloyDb {
        records: Records::new(
            host,
            "gcp-alloydb",
            "gcp-alloydb-operations",
            "google.cloud.alloydb.v1",
        ),
        logins: Store::new(host.state.clone(), "gcp-alloydb-logins"),
        host: host.clone(),
    })
}

fn cluster_of(name: &str) -> String {
    name.split('/').take(6).collect::<Vec<_>>().join("/")
}

fn server_key(sb: &SandboxId, cluster: &str) -> String {
    format!("{}/gcp-alloydb/{cluster}", sb.0)
}

fn is_primary(instance: &Value) -> bool {
    instance["instanceType"] == "PRIMARY"
}

impl AlloyDb {
    fn instances(&self, sb: &SandboxId, cluster: &str) -> Vec<(String, Value)> {
        self.records.list(sb, &format!("{cluster}/instances"))
    }
}

impl Rules for AlloyDb {
    fn create(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        body: &mut Value,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let id = name.rsplit('/').next().unwrap_or_default();
        match kind.collection {
            "clusters" => {
                aip::check_id(id)?;
                let network = body["networkConfig"]["network"]
                    .as_str()
                    .or_else(|| body["network"].as_str());
                if network.is_none_or(str::is_empty) && !body["pscConfig"].is_object() {
                    return Err(invalid("networkConfig.network is required."));
                }
                match body["databaseVersion"].as_str() {
                    None | Some("") => body["databaseVersion"] = json!("POSTGRES_17"),
                    Some(v) if VERSIONS.contains(&v) => {}
                    Some(v) => return Err(invalid(format!("Unsupported databaseVersion '{v}'."))),
                }
                let initial = body.as_object_mut().and_then(|o| o.remove("initialUser"));
                let initial = initial.unwrap_or_default();
                let password = initial["password"].as_str().unwrap_or_default();
                if password.is_empty() {
                    return Err(invalid("initialUser.password is required."));
                }
                let user = initial["user"].as_str().filter(|u| !u.is_empty());
                let login = json!({"user": user.unwrap_or("postgres"), "password": password});
                self.logins.put(sb, name, &login)?;
                body["clusterType"] = json!("PRIMARY");
            }
            "instances" => {
                aip::check_id(id)?;
                let cluster = cluster_of(name);
                let others = self.instances(sb, &cluster);
                match body["instanceType"].as_str() {
                    Some("PRIMARY") => {
                        if others.iter().any(|(_, i)| is_primary(i)) {
                            return Err(precondition(
                                "The cluster already has a primary instance.",
                            ));
                        }
                    }
                    Some("READ_POOL") => {
                        if !others.iter().any(|(_, i)| is_primary(i)) {
                            return Err(precondition(
                                "Create the primary instance before a read pool.",
                            ));
                        }
                        if body["readPoolConfig"]["nodeCount"].as_u64().unwrap_or(0) == 0 {
                            return Err(invalid("readPoolConfig.nodeCount is required."));
                        }
                    }
                    _ => return Err(invalid("instanceType must be PRIMARY or READ_POOL.")),
                }
                let address = others
                    .iter()
                    .find(|(_, i)| is_primary(i))
                    .map(|(_, i)| i["ipAddress"].clone());
                body["ipAddress"] = address.unwrap_or_else(|| {
                    let n = self
                        .instances(sb, "projects/-/locations/-/clusters/-")
                        .len()
                        + 2;
                    json!(format!(
                        "10.{}.{}.{}",
                        100 + n / 65536,
                        n / 256 % 256,
                        n % 256
                    ))
                });
            }
            _ => {
                let kind = body["userType"]
                    .as_str()
                    .unwrap_or("ALLOYDB_BUILT_IN")
                    .to_string();
                if !["ALLOYDB_BUILT_IN", "ALLOYDB_IAM_USER"].contains(&kind.as_str()) {
                    return Err(invalid("Unsupported userType."));
                }
                body["userType"] = json!(kind);
                let password = body.as_object_mut().and_then(|o| o.remove("password"));
                if kind == "ALLOYDB_BUILT_IN" && password.is_none() {
                    return Err(invalid("password is required for a built-in user."));
                }
                return Ok(());
            }
        }
        body["uid"] = json!(self.host.ids.uuid().to_string());
        body["state"] = json!("READY");
        Ok(())
    }

    fn update(
        &self,
        _ctx: &RequestContext,
        kind: &Kind,
        _name: &str,
        _old: &Value,
        new: &mut Value,
    ) -> Result<(), CloudError> {
        if let Some(o) = new.as_object_mut() {
            if kind.collection == "users" {
                o.remove("password");
            }
            o.remove("initialUser");
        }
        Ok(())
    }

    fn delete(
        &self,
        ctx: &RequestContext,
        kind: &Kind,
        name: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        match kind.collection {
            "clusters" => {
                let instances = self.instances(sb, name);
                if !instances.is_empty() && query(input, "force") != Some("true") {
                    return Err(precondition(
                        "The cluster has instances; delete them first or set force.",
                    ));
                }
                for (instance, _) in instances {
                    self.records.remove(sb, &instance);
                }
                for (user, _) in self.records.list(sb, &format!("{name}/users")) {
                    self.records.remove(sb, &user);
                }
                self.logins.delete(sb, name);
            }
            "instances" => {
                let instances = self.instances(sb, &cluster_of(name));
                let primary = instances.iter().any(|(n, i)| n == name && is_primary(i));
                if primary && instances.len() > 1 {
                    return Err(precondition("Delete the read pools before the primary."));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl AlloyDb {
    /// Starts the server behind a new primary and puts its address on the instance.
    async fn start(&self, ctx: &RequestContext, out: &mut OpOutput) -> Result<(), CloudError> {
        let sb = &ctx.sandbox;
        let Body::Json(operation) = &mut out.body else {
            return Ok(());
        };
        let name = operation["response"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if !is_primary(&operation["response"]) {
            return Ok(());
        }
        let cluster = cluster_of(&name);
        let version = self.records.require(sb, &cluster)?["databaseVersion"].clone();
        let login = self.logins.get(sb, &cluster).unwrap_or_default();
        let spec = Spec::new(Engine::Postgres)
            .version(version.as_str().unwrap_or_default())
            .user(login["user"].as_str().unwrap_or_default())
            .password(login["password"].as_str().unwrap_or_default())
            .standard_port();
        match DbServers::of(&self.host)
            .ensure(&server_key(sb, &cluster), &spec)
            .await
        {
            Ok(Some(endpoint)) => {
                let _guard = self.records.lock();
                let mut instance = self.records.require(sb, &name)?;
                instance["ipAddress"] = json!(endpoint.host);
                self.records.put(sb, &name, &instance)?;
                operation["response"]["ipAddress"] = json!(endpoint.host);
                self.records.put_operation(sb, operation)?;
            }
            Ok(None) => {}
            Err(e) => {
                self.records.remove(sb, &name);
                return Err(CloudError::internal(e));
            }
        }
        Ok(())
    }

    fn instance(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<(String, Value), CloudError> {
        let name = aip::name_of(op, input);
        let instance = self.records.require(&ctx.sandbox, &name)?;
        Ok((name, instance))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for AlloyDb {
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
        mcle_cloud_gcp::refuse_dry_run(&input)?;
        let name = meta.name;
        let sb = &ctx.sandbox;
        let (collection, verb) = name
            .rsplit_once('.')
            .map(|(head, verb)| (head.rsplit('.').next().unwrap_or_default(), verb))
            .unwrap_or_default();
        let servers = DbServers::of(&self.host);
        let kind = match collection {
            "operations" => return self.records.operations_op(ctx, name, &input),
            "clusters" => &CLUSTER,
            "instances" => &INSTANCE,
            "users" => &USER,
            _ => return Err(CloudError::not_implemented("alloydb", name)),
        };
        match verb {
            "getConnectionInfo" => {
                let (full, instance) = self.instance(ctx, name, &input)?;
                return Ok(OpOutput::json(json!({
                    "name": format!("{full}/connectionInfo"),
                    "ipAddress": instance["ipAddress"],
                    "instanceUid": instance["uid"],
                })));
            }
            "restart" => {
                let (full, instance) = self.instance(ctx, name, &input)?;
                servers
                    .control(&server_key(sb, &cluster_of(&full)), Control::Restart)
                    .await
                    .map_err(CloudError::internal)?;
                return Ok(OpOutput::json(
                    self.records.operation(sb, &full, "restart", instance)?,
                ));
            }
            _ => {}
        }
        // The password of a user write, which the record does not keep.
        let password = input.body["password"].as_str().map(str::to_string);
        let full = aip::name_of(name, &input);
        let ends_server = verb == "delete"
            && match collection {
                "clusters" => true,
                "instances" => self.records.get(sb, &full).is_some_and(|i| is_primary(&i)),
                _ => false,
            };
        let mut out = self.records.serve(ctx, name, &input, kind, self)?;
        match (collection, verb) {
            ("instances", "create") => self.start(ctx, &mut out).await?,
            ("users", "create" | "patch") => {
                let user = match &out.body {
                    Body::Json(u) => u["name"].as_str().unwrap_or_default().to_string(),
                    _ => String::new(),
                };
                if let Some(password) = password {
                    let id = user.rsplit('/').next().unwrap_or_default();
                    servers
                        .create_user(&server_key(sb, &cluster_of(&user)), id, &password)
                        .await
                        .map_err(CloudError::internal)?;
                }
            }
            _ => {}
        }
        if ends_server {
            servers.release(&server_key(sb, &cluster_of(&full))).await;
        }
        Ok(out)
    }
}
