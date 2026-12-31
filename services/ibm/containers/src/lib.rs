#![forbid(unsafe_code)]

//! IBM Cloud Kubernetes Service clusters. Without `--kubernetes` a cluster is a record; with it,
//! MCLE runs a real Kubernetes for it and the kubeconfig reaches that.

#[path = "../gen/mod.rs"]
pub mod gen;

mod kubeconfig;
mod pools;

use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_cloud_ibm::CLUSTER_KIND;
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway, NodeLabels};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::Arc;

const PREFIX: &str = "ibm|";
const VERSION: &str = "1.33.5";

static CLUSTER: Kind = Kind::new(CLUSTER_KIND, "Cluster");

pub struct Containers {
    records: Records,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Containers {
        records: Records::new(host),
        host: host.clone(),
    })
}

struct Owner {
    host: Host,
    sandbox: SandboxId,
    id: String,
}

#[async_trait::async_trait]
impl ClusterOwner for Owner {
    fn exists(&self) -> bool {
        let store: Store<Value> = Store::new(self.host.state.clone(), records::NS);
        store
            .get(&self.sandbox, &format!("{CLUSTER_KIND}/{}", self.id))
            .is_some()
    }

    /// The token is an IAM access token, whose holder is asked for the cluster's kubeconfig.
    async fn authenticate(&self, gateway: Gateway, token: &str) -> Option<String> {
        let authorization = format!("Bearer {token}");
        let headers = [
            ("authorization", authorization.as_str()),
            ("content-type", "application/json"),
            ("x-mcle-sandbox", self.sandbox.0.as_str()),
        ];
        let body = json!({"cluster": self.id, "format": "yaml"}).to_string();
        let status = gateway
            .status(
                "POST",
                "containers.cloud.ibm.com",
                "/global/v2/applyRBACAndGetKubeconfig",
                &headers,
                &body,
            )
            .await?;
        (status == 200).then(|| "mcle:iks".to_string())
    }
}

fn key(id: &str) -> String {
    format!("{PREFIX}{id}")
}

fn start(host: &Host, sandbox: &SandboxId, id: &str) {
    let owner = Arc::new(Owner {
        host: host.clone(),
        sandbox: sandbox.clone(),
        id: id.into(),
    });
    let compute = Compute::of(host);
    compute.create_cluster(sandbox, &key(id), json!({"id": id}), owner);
    let labels = node_labels(host.clone(), sandbox.clone(), id.into());
    compute.label_nodes(sandbox, &key(id), labels);
}

/// MCLE's one node stands for every worker pool: it takes their labels, and the name of the
/// oldest pool.
fn node_labels(host: Host, sb: SandboxId, cluster: String) -> Arc<NodeLabels> {
    Arc::new(move || {
        let store: Store<Value> = Store::new(host.state.clone(), records::NS);
        let mut pools: Vec<Value> = store
            .list(&sb, &format!("{}/", pools::POOL.key))
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| p["clusterID"] == cluster.as_str())
            .collect();
        pools.sort_by(|a, b| a["createdDate"].as_str().cmp(&b["createdDate"].as_str()));
        let mut labels = std::collections::BTreeMap::new();
        for p in &pools {
            for (k, v) in p["labels"].as_object().into_iter().flatten() {
                labels.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
            }
        }
        if let Some(name) = pools.first().and_then(|p| p["poolName"].as_str()) {
            labels.insert(
                "ibm-cloud.kubernetes.io/worker-pool-name".into(),
                name.into(),
            );
        }
        labels
    })
}

/// IBM's clients look for these words to tell a deleted resource from a failed call.
fn missing(message: &str) -> CloudError {
    CloudError::new(ErrorKind::NotFound, message).with_code("not_found")
}

fn valid_name(n: &str) -> bool {
    n.len() <= 32
        && n.starts_with(|c: char| c.is_ascii_alphabetic())
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Containers {
    /// The cluster an id or a name stands for.
    fn cluster(&self, ctx: &RequestContext, named: &str) -> Result<Value, CloudError> {
        self.records
            .find(ctx, &CLUSTER, named)
            .or_else(|| {
                let all = self.records.all(ctx, &CLUSTER).into_iter();
                all.into_iter().find(|c| c["name"] == named)
            })
            .ok_or_else(|| missing("The specified cluster could not be found."))
    }

    /// The record with what follows from its worker pools, and the state of the cluster MCLE
    /// runs for it if it runs one.
    fn view(&self, ctx: &RequestContext, mut c: Value) -> Value {
        let id = c["id"].as_str().unwrap_or_default().to_string();
        let pools = self.pools(ctx, &id);
        let (mut workers, mut vpcs, mut zones) = (0, Vec::new(), Vec::new());
        for p in &pools {
            let in_pool = p["zones"].as_array().cloned().unwrap_or_default();
            workers += pools::size(p) * in_pool.len() as u64;
            if !vpcs.contains(&p["vpcID"]) {
                vpcs.push(p["vpcID"].clone());
            }
            for z in in_pool {
                if !zones.contains(&z["id"]) {
                    zones.push(z["id"].clone());
                }
            }
        }
        if !pools.is_empty() {
            c["workerCount"] = json!(workers);
            c["vpcs"] = json!(vpcs);
            c["workerZones"] = json!(zones);
        }
        self.states(ctx, &id, &mut c);
        if c["state"] == "normal" {
            let name = c["name"].as_str().unwrap_or_default().to_ascii_lowercase();
            let region = c["region"].as_str().unwrap_or_default();
            let host = format!("{name}-{id}-0000.{region}.containers.appdomain.cloud");
            c["ingress"] = json!({"hostname": host, "secretName": format!("{name}-{id}-0000")});
        }
        c["features"] = json!({"keyProtectEnabled": false, "pullSecretApplied": true});
        c
    }

    fn states(&self, ctx: &RequestContext, id: &str, c: &mut Value) {
        let Some(status) = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key(id)) else {
            return;
        };
        let (state, master, health, message) = match status.phase {
            ClusterPhase::Creating => {
                let message = "Deploying".to_string();
                ("deploying", "deploying", "unavailable", message)
            }
            ClusterPhase::Ready => ("normal", "deployed", "normal", "Ready".to_string()),
            ClusterPhase::Failed(why) => ("deploy_failed", "deploy_failed", "error", why),
        };
        c["state"] = json!(state);
        c["masterState"] = json!(master);
        c["masterStatus"] = json!(message);
        c["masterHealth"] = json!(health);
        c["lifecycle"] = json!({"masterState": master, "masterStatus": message,
            "masterHealth": health, "masterStatusModifiedDate": c["createdDate"],
            "modifiedDate": c["createdDate"]});
        let url = if status.endpoint.is_empty() {
            String::new()
        } else {
            format!("https://{}", status.endpoint)
        };
        c["masterURL"] = json!(url);
        c["serverURL"] = json!(url);
        c["publicServiceEndpointURL"] = json!(url);
        c["serviceEndpoints"] = json!({"publicServiceEndpointEnabled": true,
            "publicServiceEndpointURL": url, "privateServiceEndpointEnabled": false,
            "privateServiceEndpointURL": ""});
    }

    /// What Red Hat OpenShift on VPC asks for beyond a Kubernetes cluster.
    fn check_openshift(
        &self,
        ctx: &RequestContext,
        body: &Value,
        version: &str,
    ) -> Result<(), CloudError> {
        let number = version.trim_end_matches("_openshift");
        if !number.starts_with("4.")
            || !number
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(records::invalid(format!(
                "Unsupported OpenShift version `{version}`."
            )));
        }
        let cos = body["cosInstanceCRN"].as_str().unwrap_or_default();
        if self
            .records
            .instance(ctx, "cloud-object-storage", cos)
            .is_none()
        {
            return Err(records::invalid(
                "An OpenShift cluster needs the CRN of a Cloud Object Storage instance in \
                 cosInstanceCRN.",
            ));
        }
        let zones = body["workerPool"]["zones"].as_array().map_or(0, Vec::len);
        let per_zone = body["workerPool"]["workerCount"].as_u64().unwrap_or(0);
        if per_zone * (zones as u64) < 2 {
            return Err(records::invalid(
                "An OpenShift cluster needs at least two workers.",
            ));
        }
        Ok(())
    }

    fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let name = b["name"].as_str().unwrap_or_default();
        if !valid_name(name) {
            return Err(records::invalid(
                "The cluster name must start with a letter and have at most 32 letters, digits, \
                 `-` or `_`.",
            ));
        }
        if self.cluster(ctx, name).is_ok() {
            return Err(conflict(format!("A cluster named {name} already exists.")));
        }
        let (account, mut group, region) = records::scope(ctx);
        let header = input
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("x-auth-resource-group"));
        if let Some((_, g)) = header.filter(|(_, g)| !g.is_empty()) {
            group = g.clone();
        }
        let id = self.host.ids.alnum(20).to_ascii_lowercase();
        let version = b["kubeVersion"]
            .as_str()
            .filter(|v| !v.is_empty())
            .unwrap_or(VERSION);
        let openshift = version.ends_with("_openshift");
        if openshift {
            self.check_openshift(ctx, b, version)?;
        }
        let crn =
            format!("crn:v1:bluemix:public:containers-kubernetes:{region}:a/{account}:{id}::");
        if b["workerPool"]["workerCount"].as_u64() == Some(0) {
            return Err(records::invalid("A cluster needs at least one worker."));
        }
        if b["workerPool"]["zones"]
            .as_array()
            .is_none_or(Vec::is_empty)
        {
            return Err(records::invalid("At least one zone is required."));
        }
        // Unlike a pool added later, which gets its zones afterwards, this one has them.
        let pool = self.new_pool(ctx, &id, "default", &b["workerPool"])?;
        let now = self.records.now();
        let cluster = json!({
            "id": id,
            "name": name,
            "crn": crn,
            "type": if openshift { "openshift" } else { "kubernetes" },
            "provider": b["provider"].as_str().filter(|p| !p.is_empty()).unwrap_or("vpc-gen2"),
            "region": region,
            "location": region,
            "resourceGroup": group,
            "masterKubeVersion": version,
            "targetVersion": version,
            "createdDate": now,
            "podSubnet": b["podSubnet"].as_str().filter(|s| !s.is_empty()).unwrap_or("172.17.0.0/18"),
            "serviceSubnet": b["serviceSubnet"].as_str().filter(|s| !s.is_empty()).unwrap_or("172.21.0.0/16"),
            "serviceEndpoints": {"publicServiceEndpointEnabled": b["disablePublicServiceEndpoint"] != true,
                "publicServiceEndpointURL": "", "privateServiceEndpointEnabled": false,
                "privateServiceEndpointURL": ""},
            "state": "normal",
            "masterState": "deployed",
            "masterStatus": "Ready",
            "masterHealth": "normal",
            // The v2 clients read the master's state only from here.
            "lifecycle": {"masterState": "deployed", "masterStatus": "Ready",
                "masterHealth": "normal", "masterStatusModifiedDate": now, "modifiedDate": now},
        });
        self.records.create(ctx, &CLUSTER, &id, cluster)?;
        self.store_pool(ctx, &pool)?;
        // k3s is not OpenShift, so an OpenShift cluster stays a record with `--kubernetes` too.
        if !openshift {
            start(&self.host, &ctx.sandbox, &id);
        }
        Ok(json!({"clusterID": id}))
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let query = input.query("cluster").unwrap_or_default();
        Ok(match op {
            "create_cluster" => OpOutput::json_status(201, self.create(ctx, input)?),
            "get_cluster" | "get_vpc_cluster" => {
                let c = self.cluster(ctx, query)?;
                OpOutput::json(self.view(ctx, c))
            }
            "list_clusters" => {
                let all = self.records.all(ctx, &CLUSTER);
                let all: Vec<Value> = all.into_iter().map(|c| self.view(ctx, c)).collect();
                OpOutput::json(json!(all))
            }
            "list_clusters_v1" => {
                let group = input.header("x-auth-resource-group");
                let all = self.records.all(ctx, &CLUSTER).into_iter();
                let all: Vec<Value> = all
                    .filter(|c| group.is_none_or(|g| c["resourceGroup"] == g))
                    .map(|c| {
                        let mut c = self.view(ctx, c);
                        // The classic shape spells these differently from v2.
                        c["dataCenter"] = c["workerZones"][0].clone();
                        c["ingressHostname"] = c["ingress"]["hostname"].clone();
                        c["ingressSecretName"] = c["ingress"]["secretName"].clone();
                        c
                    })
                    .collect();
                OpOutput::json(json!(all))
            }
            "remove_cluster" => {
                let c = self.cluster(ctx, input.param("idOrName").unwrap_or_default())?;
                let id = c["id"].as_str().unwrap_or_default();
                self.records.delete(ctx, &CLUSTER, id)?;
                self.drop_pools(ctx, id);
                Compute::of(&self.host).delete_cluster(&ctx.sandbox, &key(id));
                OpOutput::empty(204)
            }
            "get_rbac_status" => {
                self.cluster(ctx, query)?;
                OpOutput::json(json!({"synchronized": true, "error": false}))
            }
            "get_kubeconfig" => self.kubeconfig(ctx, input)?,
            "list_cluster_albs" => {
                let c = self.cluster(ctx, query)?;
                OpOutput::json(json!({"id": c["id"], "region": c["region"], "alb": []}))
            }
            "create_worker_pool" => {
                OpOutput::json_status(201, self.create_worker_pool(ctx, input)?)
            }
            "get_worker_pool" => OpOutput::json(self.get_worker_pool(ctx, input)?),
            "list_worker_pools" => OpOutput::json(self.list_worker_pools(ctx, input)?),
            "list_workers" => OpOutput::json(self.list_workers(ctx, input)?),
            "get_worker" => OpOutput::json(self.get_worker(ctx, input)?),
            "add_worker_pool_zone" => {
                self.add_zone(ctx, input)?;
                OpOutput::empty(201)
            }
            "remove_worker_pool_zone" => {
                self.remove_zone(ctx, input)?;
                OpOutput::empty(204)
            }
            "patch_worker_pool" => {
                self.patch_worker_pool(ctx, input)?;
                OpOutput::empty(202)
            }
            "delete_worker_pool" => {
                self.delete_worker_pool(ctx, input)?;
                OpOutput::empty(204)
            }
            "resize_worker_pool"
            | "set_worker_pool_labels"
            | "set_worker_pool_taints"
            | "set_worker_pool_operating_system" => {
                self.set_on_pool(ctx, op, input)?;
                OpOutput::empty(202)
            }
            _ => return Err(CloudError::not_implemented("containers", op)),
        })
    }

    fn resume(&self, sandboxes: &[SandboxId]) {
        let compute = Compute::of(&self.host);
        if !compute.kubernetes() {
            return;
        }
        for sb in sandboxes {
            for (_, data) in compute.desired_clusters(sb, PREFIX) {
                if let Some(id) = data["id"].as_str() {
                    start(&self.host, sb, id);
                }
            }
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Containers {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.resume(sandboxes);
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
        self.handle(ctx, meta.name, &input)
    }
}
