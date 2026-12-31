#![forbid(unsafe_code)]
//! OCI Cache: clusters and their nodes. With a data plane (`--sidecars` or
//! `MCLE_EXTERNAL_REDIS_URL`) a cluster gets a Valkey server, reached at its primary,
//! replicas and discovery endpoints.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids, WORK_REQUEST};
use mcle_engine_dbserver::{DbServers, Endpoint, Engine, Spec};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

static CLUSTER: Kind = Kind::new(
    "RedisCluster",
    "RedisClusters",
    "redisClusterId",
    "rediscluster",
    "ACTIVE",
)
.with_tombstone("DELETED");

/// Serializes every change to a cluster, so that an update, a move and a delete of one cluster
/// cannot undo each other. Never held across an await.
static WRITES: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    WRITES.lock().unwrap_or_else(PoisonError::into_inner)
}

const VERSIONS: [&str; 5] = [
    "V7_0_5",
    "REDIS_7_0",
    "VALKEY_7_2",
    "VALKEY_8_1",
    "VALKEY_9_2",
];
const UPDATABLE: [&str; 8] = [
    "displayName",
    "nodeCount",
    "nodeMemoryInGBs",
    "shardCount",
    "softwareVersion",
    "nsgIds",
    "freeformTags",
    "definedTags",
];
const UNSUPPORTED: [&str; 4] = [
    "backupId",
    "importFromObjectStorageDetails",
    "primaryClusterId",
    "ociCacheConfigSetId",
];

pub struct Cache {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Cache {
        ocids: Ocids::new(host),
        host: host.clone(),
    })
}

fn refuse_unsupported(body: &Value) -> Result<(), CloudError> {
    match UNSUPPORTED.iter().find(|k| !body[**k].is_null()) {
        Some(k) => Err(ocid::invalid(format!("MCLE does not support {k}"))),
        None => Ok(()),
    }
}

/// The documented limits of the settings `body` sends.
fn validate(body: &Value, sharded: bool) -> Result<(), CloudError> {
    if let Some(v) = body.get("nodeCount").filter(|v| !v.is_null()) {
        if !v.as_u64().is_some_and(|n| (1..=5).contains(&n)) {
            return Err(ocid::invalid("nodeCount must be between 1 and 5"));
        }
    }
    if let Some(v) = body.get("nodeMemoryInGBs").filter(|v| !v.is_null()) {
        if !v.as_f64().is_some_and(|n| (2.0..=500.0).contains(&n)) {
            return Err(ocid::invalid("nodeMemoryInGBs must be between 2 and 500"));
        }
    }
    if let Some(v) = body.get("softwareVersion").filter(|v| !v.is_null()) {
        if !v.as_str().is_some_and(|s| VERSIONS.contains(&s)) {
            return Err(ocid::invalid(format!(
                "Software version {v} is not supported"
            )));
        }
    }
    let shards = body.get("shardCount").filter(|v| !v.is_null());
    match shards {
        Some(_) if !sharded => Err(ocid::invalid("shardCount applies to sharded clusters")),
        Some(v) if !v.as_u64().is_some_and(|n| (1..=99).contains(&n)) => {
            Err(ocid::invalid("shardCount must be between 1 and 99"))
        }
        _ => Ok(()),
    }
}

fn server_key(ctx: &RequestContext, id: &str) -> String {
    format!("{}/oci-redis/{id}", ctx.sandbox.0)
}

/// `nodeCount` nodes in each shard, all at the cluster's primary endpoint.
fn nodes(cluster: &Value) -> Vec<Value> {
    let per_shard = cluster["nodeCount"].as_u64().unwrap_or(1);
    let shards = cluster["shardCount"].as_u64().unwrap_or(1).max(1);
    let name = cluster["displayName"].as_str().unwrap_or_default();
    (0..shards * per_shard)
        .map(|i| {
            json!({
                "displayName": format!("{name}-{i}"),
                "privateEndpointFqdn": cluster["primaryFqdn"],
                "privateEndpointIpAddress": cluster["primaryEndpointIpAddress"],
            })
        })
        .collect()
}

fn detailed(mut cluster: Value) -> Value {
    cluster["nodeCollection"] = json!({"items": nodes(&cluster)});
    cluster
}

fn accepted(work_request: String) -> OpOutput {
    OpOutput::empty(202).with_header(WORK_REQUEST, work_request)
}

impl Cache {
    async fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let body = &input.body;
        for k in [
            "displayName",
            "compartmentId",
            "softwareVersion",
            "subnetId",
        ] {
            if body[k].as_str().unwrap_or_default().is_empty() {
                return Err(ocid::invalid(format!("{k} is required")));
            }
        }
        for k in ["nodeCount", "nodeMemoryInGBs"] {
            if body[k].is_null() {
                return Err(ocid::invalid(format!("{k} is required")));
            }
        }
        refuse_unsupported(body)?;
        let mode = body["clusterMode"].as_str().unwrap_or("NONSHARDED");
        if !["SHARDED", "NONSHARDED"].contains(&mode) {
            return Err(ocid::invalid("clusterMode must be SHARDED or NONSHARDED"));
        }
        let sharded = mode == "SHARDED";
        if sharded && body["shardCount"].is_null() {
            return Err(ocid::invalid(
                "shardCount is required for a sharded cluster",
            ));
        }
        validate(body, sharded)?;

        let mut b: Map<String, Value> = body.as_object().cloned().unwrap_or_default();
        b.retain(|k, _| {
            !matches!(
                k.as_str(),
                "id" | "lifecycleState" | "lifecycleDetails" | "nodeCollection" | "systemTags"
            )
        });
        let id = self.ocids.new_ocid(ctx, CLUSTER.ocid);
        let region = Ocids::region(ctx);
        let suffix = &id[id.len() - 12..];
        let fqdn = |label: &str| format!("{label}-{suffix}.redis.{region}.oci.oraclecloud.com");
        defaults(
            &mut b,
            json!({
                "id": id,
                "clusterMode": mode,
                "clusterRole": "STANDALONE",
                "nsgIds": [],
                "timeUpdated": self.ocids.now(),
                "primaryFqdn": fqdn("primary"),
                "primaryEndpointIpAddress": "10.0.0.10",
                "replicasFqdn": fqdn("replicas"),
                "replicasEndpointIpAddress": "10.0.0.11",
            }),
        );
        if sharded {
            defaults(
                &mut b,
                json!({"discoveryFqdn": fqdn("discovery"), "discoveryEndpointIpAddress": "10.0.0.12"}),
            );
        }
        let mut spec = Spec::new(Engine::Redis)
            .version(engine_version(
                body["softwareVersion"].as_str().unwrap_or_default(),
            ))
            .standard_port();
        if sharded {
            spec = spec.cluster_mode();
        }
        let key = server_key(ctx, &id);
        let servers = DbServers::of(&self.host);
        if let Some(ep) = servers
            .ensure(&key, &spec)
            .await
            .map_err(CloudError::internal)?
        {
            point_at(&mut b, &ep, sharded);
        }
        let cluster = match self.ocids.create(ctx, &CLUSTER, b) {
            Ok(c) => c,
            Err(e) => {
                servers.release(&key).await;
                return Err(e);
            }
        };
        let (ocids, sandbox, owned) = (self.ocids.clone(), ctx.sandbox.clone(), id.clone());
        servers.release_when(key, move || ocids.alive(&sandbox, &CLUSTER, &owned));
        let request = self
            .ocids
            .work_request(ctx, &CLUSTER, "CREATED", &cluster)?;
        Ok(OpOutput::json(detailed(cluster)).with_header(WORK_REQUEST, request))
    }

    fn get(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.ocids.get(ctx, &CLUSTER, id)
    }

    /// The cluster, unless it has been deleted.
    fn live(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        let c = self.get(ctx, id)?;
        if c["lifecycleState"] == "DELETED" {
            return Err(ocid::not_found(CLUSTER.noun, id));
        }
        Ok(c)
    }

    fn update(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param(CLUSTER.param).unwrap_or_default();
        refuse_unsupported(&input.body)?;
        let _guard = lock();
        let current = self.live(ctx, id)?;
        validate(&input.body, current["clusterMode"] == "SHARDED")?;
        let mut patch = Map::new();
        for k in UPDATABLE {
            if let Some(v) = input.body.get(k).filter(|v| !v.is_null()) {
                patch.insert(k.into(), v.clone());
            }
        }
        patch.insert("timeUpdated".into(), json!(self.ocids.now()));
        let cluster = self
            .ocids
            .update(ctx, &CLUSTER, id, &Value::Object(patch))?;
        Ok(accepted(
            self.ocids
                .work_request(ctx, &CLUSTER, "UPDATED", &cluster)?,
        ))
    }

    fn change_compartment(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(CLUSTER.param).unwrap_or_default();
        let target = input.body_str("compartmentId").unwrap_or_default();
        if target.is_empty() {
            return Err(ocid::invalid("compartmentId is required"));
        }
        let _guard = lock();
        self.live(ctx, id)?;
        self.ocids.change_compartment(ctx, &CLUSTER, id, target)?;
        let cluster = self.get(ctx, id)?;
        Ok(accepted(
            self.ocids
                .work_request(ctx, &CLUSTER, "UPDATED", &cluster)?,
        ))
    }

    async fn delete(&self, ctx: &RequestContext, id: &str) -> Result<OpOutput, CloudError> {
        let request = {
            let _guard = lock();
            let gone = self.ocids.delete(ctx, &CLUSTER, id)?;
            self.ocids.work_request(ctx, &CLUSTER, "DELETED", &gone)?
        };
        DbServers::of(&self.host)
            .release(&server_key(ctx, id))
            .await;
        Ok(accepted(request))
    }

    async fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param(CLUSTER.param).unwrap_or_default();
        Ok(match op {
            "CreateRedisCluster" => self.create(ctx, input).await?,
            "GetRedisCluster" => ocid::one(detailed(self.get(ctx, id)?)),
            "ListRedisClusters" => {
                OpOutput::json(json!({"items": self.ocids.list(ctx, &CLUSTER, input)}))
            }
            "UpdateRedisCluster" => self.update(ctx, input)?,
            "ChangeRedisClusterCompartment" => self.change_compartment(ctx, input)?,
            "DeleteRedisCluster" => self.delete(ctx, id).await?,
            "ListRedisClusterNodes" => {
                OpOutput::json(json!({"items": nodes(&self.live(ctx, id)?)}))
            }
            "ListWorkRequests" => OpOutput::json(
                json!({"items": self.ocids.work_requests(ctx, input.query("compartmentId"))}),
            ),
            "ListWorkRequestErrors" | "ListWorkRequestLogs" => {
                self.ocids
                    .serve_work_requests(ctx, "GetWorkRequest", input)
                    .unwrap_or_else(|| Err(CloudError::not_implemented("redis", op)))?;
                OpOutput::json(json!({"items": []}))
            }
            _ => self
                .ocids
                .serve_work_requests(ctx, op, input)
                .unwrap_or_else(|| Err(CloudError::not_implemented("redis", op)))?,
        })
    }
}

/// The server version standing in for an OCI Cache software version.
fn engine_version(software: &str) -> &'static str {
    match software {
        "VALKEY_7_2" => "7.2",
        "VALKEY_8_1" => "8.1",
        "VALKEY_9_2" => "9",
        _ => "7.0",
    }
}

fn point_at(b: &mut Map<String, Value>, ep: &Endpoint, sharded: bool) {
    let mut names = vec!["primary", "replicas"];
    if sharded {
        names.push("discovery");
    }
    // The API reports no port: a server elsewhere than 6379 names it in its host name.
    let fqdn = if ep.port == Engine::Redis.port() {
        ep.host.clone()
    } else {
        format!("{}:{}", ep.host, ep.port)
    };
    for name in names {
        b.insert(format!("{name}Fqdn"), json!(fqdn));
        b.insert(format!("{name}EndpointIpAddress"), json!(ep.host));
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Cache {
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
        self.serve(ctx, meta.name, &input).await
    }
}
