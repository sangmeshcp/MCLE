#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod kubernetes;

use mcle_cloud_gcp::ts;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CLUSTER: &str = "gke_cluster";
const OPERATION: &str = "gke_operation";
/// Compute keeps instance group managers under this kind; node pools publish their size there
/// because the Terraform provider reads `node_count` back from Compute.
const IGM: &str = "instanceGroupManager";
const BASE: &str = "https://container.googleapis.com/v1/";
const COMPUTE: &str = "https://www.googleapis.com/compute/v1/";
const VERSION: &str = "1.33.5-gke.1162000";

/// GKE clusters and node pools. Node pools live inside the cluster document, as the API
/// returns them; every mutation answers with a finished operation.
pub struct Container {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Container {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn error(kind: ErrorKind, status: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(status)
}

fn merge(dst: &mut Value, src: &Value) {
    let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) else {
        *dst = src.clone();
        return;
    };
    for (k, v) in s {
        match d.get_mut(k) {
            Some(cur) if cur.is_object() && v.is_object() => merge(cur, v),
            _ => {
                d.insert(k.clone(), v.clone());
            }
        }
    }
}

fn valid_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b[b.len() - 1] != b'-'
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "INVALID_ARGUMENT", msg)
}

fn is_zone(location: &str) -> bool {
    location.matches('-').count() == 2
}

fn region_of(location: &str) -> &str {
    if is_zone(location) {
        location.rsplit_once('-').map_or(location, |(r, _)| r)
    } else {
        location
    }
}

fn camel(desired: &str) -> String {
    let mut c = desired.chars();
    c.next()
        .map(|f| f.to_ascii_lowercase().to_string() + c.as_str())
        .unwrap_or_default()
}

impl Container {
    fn loc(input: &OpInput) -> (String, String) {
        (
            input.param("projectsId").unwrap_or_default().to_string(),
            input.param("locationsId").unwrap_or_default().to_string(),
        )
    }

    fn cluster_key(input: &OpInput) -> String {
        let (p, l) = Self::loc(input);
        format!(
            "projects/{p}/locations/{l}/clusters/{}",
            input.param("clustersId").unwrap_or_default()
        )
    }

    fn cluster(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let key = Self::cluster_key(input);
        self.engine.get(&ctx.sandbox, CLUSTER, &key).ok_or_else(|| {
            error(
                ErrorKind::NotFound,
                "NOT_FOUND",
                format!("Not found: {key}."),
            )
        })
    }

    fn operation(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        ty: &str,
        target: &str,
    ) -> Result<Value, CloudError> {
        let (p, l) = Self::loc(input);
        let now = self.host.clock.now();
        let name = format!(
            "operation-{}-{}",
            now.unix_timestamp() * 1000,
            self.host.ids.pick_alphabet(8, b"0123456789abcdef")
        );
        let body = json!({
            "name": name,
            "zone": l,
            "operationType": ty,
            "status": "DONE",
            "selfLink": format!("{BASE}projects/{p}/locations/{l}/operations/{name}"),
            "targetLink": format!("{BASE}{target}"),
            "startTime": ts(now),
            "endTime": ts(now),
        });
        let parent = format!("projects/{p}/locations/{l}/operations/");
        let t = CrudTarget {
            id: format!("{parent}{name}"),
            name,
            parent,
        };
        self.engine
            .create(&ctx.sandbox, OPERATION, &t, body.clone())?;
        Ok(body)
    }

    fn set_igm_size(&self, ctx: &RequestContext, url: &str, size: u64) {
        let Some(key) = url.strip_prefix(COMPUTE) else {
            return;
        };
        if let Some(rec) = self.engine.get(&ctx.sandbox, IGM, key) {
            let mut body = rec.body.clone();
            body["targetSize"] = json!(size);
            let _ = self.engine.replace(&ctx.sandbox, rec, body);
        }
    }

    fn drop_igms(&self, ctx: &RequestContext, pool: &Value) {
        for url in pool["instanceGroupUrls"].as_array().into_iter().flatten() {
            if let Some(key) = url.as_str().and_then(|u| u.strip_prefix(COMPUTE)) {
                self.engine.delete(&ctx.sandbox, IGM, key);
            }
        }
    }

    fn node_pool(
        &self,
        ctx: &RequestContext,
        project: &str,
        cluster: &Value,
        req: &Value,
    ) -> Result<Value, CloudError> {
        let cname = cluster["name"].as_str().unwrap_or_default();
        let name = req["name"].as_str().unwrap_or("default-pool").to_string();
        let locations = match req["locations"].as_array() {
            Some(a) if !a.is_empty() => a.clone(),
            _ => cluster["locations"].as_array().cloned().unwrap_or_default(),
        };
        let count = req["initialNodeCount"].as_u64().unwrap_or(1);
        let mut pool = json!({
            "name": name,
            "config": {
                "machineType": "e2-medium",
                "diskSizeGb": 100,
                "diskType": "pd-balanced",
                "imageType": "COS_CONTAINERD",
                "serviceAccount": "default",
                "oauthScopes": ["https://www.googleapis.com/auth/cloud-platform"],
                "metadata": {"disable-legacy-endpoints": "true"},
                "shieldedInstanceConfig": {"enableIntegrityMonitoring": true},
                "loggingConfig": {"variantConfig": {"variant": "DEFAULT"}},
                "windowsNodeConfig": {},
                "kubeletConfig": {"insecureKubeletReadonlyPortEnabled": false},
                "resourceLabels": {},
            },
            "initialNodeCount": count,
            "management": {"autoUpgrade": true, "autoRepair": true},
            "maxPodsConstraint": {"maxPodsPerNode": "110"},
            "podIpv4CidrSize": 24,
            "upgradeSettings": {"maxSurge": 1, "maxUnavailable": 0, "strategy": "SURGE"},
            "networkConfig": {
                "podRange": cluster["ipAllocationPolicy"]["clusterSecondaryRangeName"].clone(),
                "podIpv4CidrBlock": cluster["clusterIpv4Cidr"].clone(),
            },
            "version": VERSION,
            "status": "RUNNING",
            "etag": self.host.ids.pick_alphabet(36, b"0123456789abcdef"),
        });
        merge(&mut pool, req);
        pool["locations"] = json!(locations);
        let mut urls = Vec::new();
        for zone in locations.iter().filter_map(Value::as_str) {
            let igm = format!(
                "gke-{}-{}-{}-grp",
                &cname[..cname.len().min(14)],
                &name[..name.len().min(14)],
                self.host.ids.pick_alphabet(8, b"0123456789abcdef")
            );
            let key = format!("projects/{project}/zones/{zone}/instanceGroupManagers/{igm}");
            let t = CrudTarget {
                id: key.clone(),
                name: igm.clone(),
                parent: format!("projects/{project}/zones/{zone}/instanceGroupManagers/"),
            };
            let body = json!({
                "kind": "compute#instanceGroupManager",
                "name": igm,
                "zone": format!("{COMPUTE}projects/{project}/zones/{zone}"),
                "targetSize": count,
                "baseInstanceName": igm.trim_end_matches("-grp"),
                "instanceGroup": format!("{COMPUTE}projects/{project}/zones/{zone}/instanceGroups/{igm}"),
                "selfLink": format!("{COMPUTE}{key}"),
                "status": {"isStable": true},
            });
            self.engine.create(&ctx.sandbox, IGM, &t, body)?;
            urls.push(format!("{COMPUTE}{key}"));
        }
        pool["instanceGroupUrls"] = json!(urls);
        Ok(pool)
    }

    fn create_cluster(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let (project, location) = Self::loc(input);
        let req = &input.body["cluster"];
        let name = req["name"].as_str().unwrap_or_default().to_string();
        if name.is_empty() {
            return Err(invalid("Cluster.name must be provided."));
        }
        if !valid_name(&name) {
            return Err(invalid(format!("Invalid cluster name: {name}.")));
        }
        let region = region_of(&location).to_string();
        let zones: Vec<String> = if is_zone(&location) {
            vec![location.clone()]
        } else {
            ["a", "b", "c"]
                .iter()
                .map(|z| format!("{region}-{z}"))
                .collect()
        };
        let key = format!("projects/{project}/locations/{location}/clusters/{name}");
        let octet = self.host.ids.pick_alphabet(2, b"123456789");
        let mut cluster = json!({
            "name": name,
            "location": location,
            "zone": location,
            "locations": zones,
            "status": "RUNNING",
            "endpoint": format!("34.172.{}.{}", &octet[..1], &octet[1..]),
            "initialClusterVersion": VERSION,
            "currentMasterVersion": VERSION,
            "currentNodeVersion": VERSION,
            "currentNodeCount": 0,
            "createTime": ts(self.host.clock.now()),
            "selfLink": format!("{BASE}{key}"),
            "id": self.host.ids.pick_alphabet(32, b"0123456789abcdef"),
            "etag": self.host.ids.pick_alphabet(36, b"0123456789abcdef"),
            "labelFingerprint": "a9dc16a7",
            "network": "default",
            "subnetwork": "default",
            "clusterIpv4Cidr": "10.4.0.0/14",
            "servicesIpv4Cidr": "34.118.224.0/20",
            "loggingService": "logging.googleapis.com/kubernetes",
            "monitoringService": "monitoring.googleapis.com/kubernetes",
            "masterAuth": {"clusterCaCertificate": "TUNMRSBjbHVzdGVyIENB"},
            "releaseChannel": {"channel": "REGULAR"},
            "defaultMaxPodsConstraint": {"maxPodsPerNode": "110"},
            "ipAllocationPolicy": {
                "useIpAliases": true,
                "clusterIpv4Cidr": "10.4.0.0/14",
                "clusterIpv4CidrBlock": "10.4.0.0/14",
                "servicesIpv4Cidr": "34.118.224.0/20",
                "servicesIpv4CidrBlock": "34.118.224.0/20",
                "clusterSecondaryRangeName": format!("gke-{name}-pods-{}", self.host.ids.pick_alphabet(8, b"0123456789abcdef")),
                "stackType": "IPV4",
                "podCidrOverprovisionConfig": {},
            },
            "addonsConfig": {
                "networkPolicyConfig": {"disabled": true},
                "gcePersistentDiskCsiDriverConfig": {"enabled": true},
            },
            "shieldedNodes": {"enabled": true},
            "databaseEncryption": {"state": "DECRYPTED"},
            "notificationConfig": {"pubsub": {}},
            "loggingConfig": {"componentConfig": {"enableComponents": ["SYSTEM_COMPONENTS", "WORKLOADS"]}},
            "monitoringConfig": {"componentConfig": {"enableComponents": ["SYSTEM_COMPONENTS"]}},
            "privateClusterConfig": {"privateEndpoint": "10.128.0.2", "publicEndpoint": "34.172.0.1"},
            "nodePoolDefaults": {"nodeConfigDefaults": {"loggingConfig": {"variantConfig": {"variant": "DEFAULT"}}}},
            "securityPostureConfig": {"mode": "BASIC", "vulnerabilityMode": "VULNERABILITY_MODE_UNSPECIFIED"},
            "enterpriseConfig": {"clusterTier": "STANDARD"},
        });
        let mut requested = req.clone();
        let pools = requested
            .as_object_mut()
            .and_then(|o| o.remove("nodePools"))
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_else(|| {
                vec![json!({"name": "default-pool", "initialNodeCount": req["initialNodeCount"].as_u64().unwrap_or(1), "config": req["nodeConfig"].clone()})]
            });
        if let Some(o) = requested.as_object_mut() {
            o.remove("nodeConfig");
        }
        merge(&mut cluster, &requested);
        let net = cluster["network"]
            .as_str()
            .unwrap_or("default")
            .rsplit('/')
            .next()
            .unwrap_or("default")
            .to_string();
        let sub = cluster["subnetwork"]
            .as_str()
            .unwrap_or("default")
            .rsplit('/')
            .next()
            .unwrap_or("default")
            .to_string();
        cluster["network"] = json!(net);
        cluster["subnetwork"] = json!(sub);
        cluster["networkConfig"] = json!({
            "network": format!("projects/{project}/global/networks/{net}"),
            "subnetwork": format!("projects/{project}/regions/{region}/subnetworks/{sub}"),
            "defaultSnatStatus": {},
            "datapathProvider": "LEGACY_DATAPATH",
        });
        let mut built = Vec::new();
        for p in &pools {
            if let Some(n) = p["name"].as_str().filter(|n| !valid_name(n)) {
                return Err(invalid(format!("Invalid node pool name: {n}.")));
            }
            let mut p = p.clone();
            if p["config"].is_null() {
                if let Some(o) = p.as_object_mut() {
                    o.remove("config");
                }
            }
            built.push(self.node_pool(ctx, &project, &cluster, &p)?);
        }
        cluster["nodePools"] = json!(built);
        let t = CrudTarget {
            id: key.clone(),
            name: name.clone(),
            parent: format!("projects/{project}/locations/{location}/clusters/"),
        };
        if self
            .engine
            .create(&ctx.sandbox, CLUSTER, &t, cluster)?
            .is_none()
        {
            for p in &built {
                self.drop_igms(ctx, p);
            }
            return Err(error(
                ErrorKind::Conflict,
                "ALREADY_EXISTS",
                format!("Already exists: {key}."),
            ));
        }
        self.operation(ctx, input, "CREATE_CLUSTER", &key)
    }

    fn with_pool(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        ty: &str,
        f: impl FnOnce(&Self, &mut Value),
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, input)?;
        let pool_name = input.param("nodePoolsId").unwrap_or_default();
        let mut body = rec.body.clone();
        let pools = body["nodePools"]
            .as_array_mut()
            .ok_or_else(|| CloudError::internal("cluster without nodePools"))?;
        let pool = pools
            .iter_mut()
            .find(|p| p["name"] == pool_name)
            .ok_or_else(|| {
                error(
                    ErrorKind::NotFound,
                    "NOT_FOUND",
                    format!("Not found: {}/nodePools/{pool_name}.", rec.id),
                )
            })?;
        f(self, pool);
        let target = format!("{}/nodePools/{pool_name}", rec.id);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        self.operation(ctx, input, ty, &target)
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let sb = &ctx.sandbox;
        let (project, location) = Self::loc(input);
        let op = op.strip_prefix("projects.locations.").unwrap_or(op);
        Ok(match op {
            "getServerConfig" => json!({
                "defaultClusterVersion": VERSION,
                "validMasterVersions": [VERSION],
                "validNodeVersions": [VERSION],
                "defaultImageType": "COS_CONTAINERD",
                "validImageTypes": ["COS_CONTAINERD", "UBUNTU_CONTAINERD"],
                "channels": [
                    {"channel": "RAPID", "defaultVersion": VERSION, "validVersions": [VERSION]},
                    {"channel": "REGULAR", "defaultVersion": VERSION, "validVersions": [VERSION]},
                    {"channel": "STABLE", "defaultVersion": VERSION, "validVersions": [VERSION]},
                ],
            }),
            "operations.get" => {
                let key = format!(
                    "projects/{project}/locations/{location}/operations/{}",
                    input.param("operationsId").unwrap_or_default()
                );
                self.engine
                    .get(sb, OPERATION, &key)
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "NOT_FOUND",
                            format!("Not found: {key}."),
                        )
                    })?
                    .body
            }
            "operations.list" => {
                let parent = format!("projects/{project}/locations/{location}/operations/");
                let ops: Vec<Value> = self
                    .engine
                    .list(sb, OPERATION, &parent)
                    .into_iter()
                    .filter(|r| r.parent == parent)
                    .map(|r| r.body)
                    .collect();
                json!({"operations": ops})
            }
            "clusters.create" => self.create_cluster(ctx, input)?,
            "clusters.get" => self.cluster(ctx, input)?.body,
            "clusters.list" => {
                let parent = format!("projects/{project}/locations/{location}/clusters/");
                let clusters: Vec<Value> = self
                    .engine
                    .list(sb, CLUSTER, &parent)
                    .into_iter()
                    .filter(|r| location == "-" || r.parent == parent)
                    .map(|r| r.body)
                    .collect();
                json!({"clusters": clusters})
            }
            "clusters.update" => {
                let rec = self.cluster(ctx, input)?;
                let mut body = rec.body.clone();
                if let Some(update) = input.body["update"].as_object() {
                    for (k, v) in update {
                        let Some(field) = k.strip_prefix("desired") else {
                            continue;
                        };
                        let field = match field {
                            "MasterVersion" => "currentMasterVersion".to_string(),
                            "NodeVersion" => "currentNodeVersion".to_string(),
                            other => camel(other),
                        };
                        if v.is_object() && body[&field].is_object() {
                            merge(&mut body[&field], v);
                        } else {
                            body[&field] = v.clone();
                        }
                    }
                }
                let key = rec.id.clone();
                self.engine.replace(sb, rec, body)?;
                self.operation(ctx, input, "UPDATE_CLUSTER", &key)?
            }
            "clusters.setResourceLabels" => {
                let rec = self.cluster(ctx, input)?;
                let mut body = rec.body.clone();
                let fp = input.body["labelFingerprint"].as_str().unwrap_or_default();
                if !fp.is_empty() && fp != body["labelFingerprint"].as_str().unwrap_or_default() {
                    return Err(error(
                        ErrorKind::Conflict,
                        "ABORTED",
                        "Label fingerprint does not match the current value; read the cluster again and retry.",
                    ));
                }
                body["resourceLabels"] = input.body["resourceLabels"].clone();
                body["labelFingerprint"] =
                    json!(self.host.ids.pick_alphabet(8, b"0123456789abcdef"));
                let key = rec.id.clone();
                self.engine.replace(sb, rec, body)?;
                self.operation(ctx, input, "SET_LABELS", &key)?
            }
            "clusters.delete" => {
                let rec = self.cluster(ctx, input)?;
                for p in rec.body["nodePools"].as_array().into_iter().flatten() {
                    self.drop_igms(ctx, p);
                }
                let key = rec.id.clone();
                self.engine.delete(sb, CLUSTER, &key);
                self.operation(ctx, input, "DELETE_CLUSTER", &key)?
            }
            "clusters.nodePools.create" => {
                let rec = self.cluster(ctx, input)?;
                let req = &input.body["nodePool"];
                let name = req["name"].as_str().unwrap_or_default();
                if name.is_empty() {
                    return Err(invalid("NodePool.name must be provided."));
                }
                if !valid_name(name) {
                    return Err(invalid(format!("Invalid node pool name: {name}.")));
                }
                if rec.body["nodePools"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|p| p["name"] == name))
                {
                    return Err(error(
                        ErrorKind::Conflict,
                        "ALREADY_EXISTS",
                        format!("Already exists: {}/nodePools/{name}.", rec.id),
                    ));
                }
                let pool = self.node_pool(ctx, &project, &rec.body, req)?;
                let mut body = rec.body.clone();
                if let Some(a) = body["nodePools"].as_array_mut() {
                    a.push(pool);
                } else {
                    body["nodePools"] = json!([pool]);
                }
                let target = format!("{}/nodePools/{name}", rec.id);
                self.engine.replace(sb, rec, body)?;
                self.operation(ctx, input, "CREATE_NODE_POOL", &target)?
            }
            "clusters.nodePools.get" => {
                let rec = self.cluster(ctx, input)?;
                let name = input.param("nodePoolsId").unwrap_or_default();
                rec.body["nodePools"]
                    .as_array()
                    .and_then(|a| a.iter().find(|p| p["name"] == name))
                    .cloned()
                    .ok_or_else(|| {
                        error(
                            ErrorKind::NotFound,
                            "NOT_FOUND",
                            format!("Not found: {}/nodePools/{name}.", rec.id),
                        )
                    })?
            }
            "clusters.nodePools.list" => {
                json!({"nodePools": self.cluster(ctx, input)?.body["nodePools"].clone()})
            }
            "clusters.nodePools.delete" => {
                let rec = self.cluster(ctx, input)?;
                let name = input.param("nodePoolsId").unwrap_or_default();
                let mut body = rec.body.clone();
                let Some(pools) = body["nodePools"].as_array_mut() else {
                    return Err(error(
                        ErrorKind::NotFound,
                        "NOT_FOUND",
                        format!("Not found: {}/nodePools/{name}.", rec.id),
                    ));
                };
                let Some(i) = pools.iter().position(|p| p["name"] == name) else {
                    return Err(error(
                        ErrorKind::NotFound,
                        "NOT_FOUND",
                        format!("Not found: {}/nodePools/{name}.", rec.id),
                    ));
                };
                let pool = pools.remove(i);
                self.drop_igms(ctx, &pool);
                let target = format!("{}/nodePools/{name}", rec.id);
                self.engine.replace(sb, rec, body)?;
                self.operation(ctx, input, "DELETE_NODE_POOL", &target)?
            }
            "clusters.nodePools.setSize" => {
                let n = input.body["nodeCount"].as_i64().unwrap_or(0);
                if n < 0 {
                    return Err(invalid("nodeCount must not be negative."));
                }
                let n = n as u64;
                self.with_pool(ctx, input, "SET_NODE_POOL_SIZE", |s, p| {
                    for url in p["instanceGroupUrls"].as_array().into_iter().flatten() {
                        if let Some(u) = url.as_str() {
                            s.set_igm_size(ctx, u, n);
                        }
                    }
                })?
            }
            "clusters.nodePools.setManagement" => {
                let m = input.body["management"].clone();
                self.with_pool(ctx, input, "SET_NODE_POOL_MANAGEMENT", |_, p| {
                    p["management"] = m
                })?
            }
            "clusters.nodePools.update" => {
                let mut patch = input.body.clone();
                if let Some(o) = patch.as_object_mut() {
                    for k in [
                        "projectId",
                        "zone",
                        "clusterId",
                        "nodePoolId",
                        "name",
                        "nodeVersion",
                        "imageType",
                    ] {
                        o.remove(k);
                    }
                }
                let version = input.body["nodeVersion"]
                    .as_str()
                    .filter(|v| !v.is_empty() && *v != "-")
                    .map(str::to_string);
                let image = input.body["imageType"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .map(str::to_string);
                self.with_pool(ctx, input, "UPGRADE_NODES", |_, p| {
                    if let Some(v) = version {
                        p["version"] = json!(v);
                    }
                    if let Some(i) = image {
                        p["config"]["imageType"] = json!(i);
                    }
                    for (k, v) in patch.as_object().into_iter().flatten() {
                        let wrapped = match k.as_str() {
                            "labels" | "resourceLabels" => Some("labels"),
                            "tags" => Some("tags"),
                            "taints" => Some("taints"),
                            _ => None,
                        };
                        if let Some(inner) = wrapped {
                            p["config"][k] = v.get(inner).cloned().unwrap_or_else(|| v.clone());
                        } else if p["config"].get(k).is_some() {
                            p["config"][k] = v.clone();
                        } else {
                            p[k] = v.clone();
                        }
                    }
                })?
            }
            _ => return Err(CloudError::not_implemented("container", op)),
        })
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Container {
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
        let mut out = self.handle(ctx, meta.name, &input)?;
        self.kubernetes(ctx, meta.name, &input, &mut out);
        Ok(OpOutput::json(out))
    }
    fn restored(&self, sandboxes: &[SandboxId]) {
        self.resume_clusters(sandboxes);
    }
}
