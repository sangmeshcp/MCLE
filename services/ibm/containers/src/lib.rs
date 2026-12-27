#![forbid(unsafe_code)]

//! IBM Cloud Kubernetes Service clusters. Without `--kubernetes` a cluster is a record; with it,
//! MCLE runs a real Kubernetes for it and the kubeconfig reaches that.

#[path = "../gen/mod.rs"]
pub mod gen;

mod kubeconfig;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_cloud_ibm::CLUSTER_KIND;
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway};
use mcle_engine_compute::{Compute, ComputeEngine};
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
    Compute::of(host).create_cluster(sandbox, &key(id), json!({"id": id}), owner);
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
            .ok_or_else(|| not_found("Cluster", named))
    }

    /// The record with the state of the cluster MCLE runs for it, if it runs one.
    fn view(&self, ctx: &RequestContext, mut c: Value) -> Value {
        let id = c["id"].as_str().unwrap_or_default().to_string();
        let Some(status) = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key(&id)) else {
            return c;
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
        c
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
        let crn =
            format!("crn:v1:bluemix:public:containers-kubernetes:{region}:a/{account}:{id}::");
        let workers = b["workerPool"]["workerCount"].as_u64().unwrap_or(0);
        let now = self.records.now();
        let cluster = json!({
            "id": id,
            "name": name,
            "crn": crn,
            "type": "kubernetes",
            "provider": b["provider"].as_str().filter(|p| !p.is_empty()).unwrap_or("vpc-gen2"),
            "region": region,
            "location": region,
            "resourceGroup": group,
            "masterKubeVersion": version,
            "targetVersion": version,
            "createdDate": now,
            "workerCount": workers,
            "podSubnet": b["podSubnet"].as_str().filter(|s| !s.is_empty()).unwrap_or("172.17.0.0/18"),
            "serviceSubnet": b["serviceSubnet"].as_str().filter(|s| !s.is_empty()).unwrap_or("172.21.0.0/16"),
            "state": "normal",
            "masterState": "deployed",
            "masterStatus": "Ready",
            "masterHealth": "normal",
            // The v2 clients read the master's state only from here.
            "lifecycle": {"masterState": "deployed", "masterStatus": "Ready",
                "masterHealth": "normal", "masterStatusModifiedDate": now, "modifiedDate": now},
        });
        self.records.create(ctx, &CLUSTER, &id, cluster)?;
        start(&self.host, &ctx.sandbox, &id);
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
            "remove_cluster" => {
                let c = self.cluster(ctx, input.param("idOrName").unwrap_or_default())?;
                let id = c["id"].as_str().unwrap_or_default();
                self.records.delete(ctx, &CLUSTER, id)?;
                Compute::of(&self.host).delete_cluster(&ctx.sandbox, &key(id));
                OpOutput::empty(204)
            }
            "get_rbac_status" => {
                self.cluster(ctx, query)?;
                OpOutput::json(json!({"synchronized": true, "error": false}))
            }
            "get_kubeconfig" => self.kubeconfig(ctx, input)?,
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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        self.handle(ctx, meta.name, &input)
    }
}
