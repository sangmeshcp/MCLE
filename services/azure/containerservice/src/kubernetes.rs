//! Real clusters with `--kubernetes`: the provisioning state they report and the kubeconfigs of
//! their credential operations. AKS clients sign in with a client certificate; Microsoft Entra
//! ID sign-in (`kubelogin`) is not emulated.

use crate::{ContainerService, CLUSTER};
use base64::Engine as _;
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway, NodeLabels};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, Host, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const PREFIX: &str = "azure|";

struct Owner {
    host: Host,
    sandbox: SandboxId,
    /// The ARM id in lower case, as records are keyed.
    id: String,
}

#[async_trait::async_trait]
impl ClusterOwner for Owner {
    fn exists(&self) -> bool {
        let engine = CrudEngine::new(&self.host);
        engine.get(&self.sandbox, CLUSTER, &self.id).is_some()
    }

    async fn authenticate(&self, _: Gateway, _: &str) -> Option<String> {
        None
    }
}

fn key(id: &str) -> String {
    format!("{PREFIX}{}", id.to_ascii_lowercase())
}

fn start(host: &Host, sandbox: &SandboxId, id: &str) {
    let id = id.to_ascii_lowercase();
    let owner = Arc::new(Owner {
        host: host.clone(),
        sandbox: sandbox.clone(),
        id: id.clone(),
    });
    let compute = Compute::of(host);
    compute.create_cluster(sandbox, &key(&id), json!({"id": id}), owner);
    let labels = node_labels(host.clone(), sandbox.clone(), id.clone());
    compute.label_nodes(sandbox, &key(&id), labels);
}

/// MCLE's one node stands for every agent pool: it takes their labels, and the name of the
/// first pool.
fn node_labels(host: Host, sb: SandboxId, id: String) -> Arc<NodeLabels> {
    Arc::new(move || {
        let Some(rec) = CrudEngine::new(&host).get(&sb, CLUSTER, &id) else {
            return BTreeMap::new();
        };
        let mut labels = BTreeMap::new();
        let pools = rec.body["properties"]["agentPoolProfiles"].as_array();
        for p in pools.into_iter().flatten() {
            for (k, v) in p["nodeLabels"].as_object().into_iter().flatten() {
                labels.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
            }
        }
        if let Some(first) = pools.and_then(|p| p.first()?["name"].as_str()) {
            labels.insert("agentpool".into(), first.into());
            labels.insert("kubernetes.azure.com/agentpool".into(), first.into());
        }
        labels
    })
}

impl ContainerService {
    pub(crate) fn start_cluster(&self, ctx: &RequestContext, id: &str) {
        start(&self.host, &ctx.sandbox, id);
    }

    pub(crate) fn stop_cluster(&self, ctx: &RequestContext, id: &str) {
        Compute::of(&self.host).delete_cluster(&ctx.sandbox, &key(id));
    }

    pub(crate) fn resume_clusters(&self, sandboxes: &[SandboxId]) {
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

    /// Sets the provisioning state of the clusters in a response, one or a list.
    pub(crate) fn observe(&self, ctx: &RequestContext, body: &mut Value) {
        if let Some(all) = body["value"].as_array_mut() {
            for cluster in all {
                self.observe_one(ctx, cluster);
            }
        } else {
            self.observe_one(ctx, body);
        }
    }

    fn observe_one(&self, ctx: &RequestContext, body: &mut Value) {
        let Some(id) = body["id"].as_str().map(String::from) else {
            return;
        };
        let Some(status) = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key(&id)) else {
            return;
        };
        let p = &mut body["properties"];
        match status.phase {
            ClusterPhase::Creating => p["provisioningState"] = json!("Creating"),
            ClusterPhase::Ready => p["provisioningState"] = json!("Succeeded"),
            ClusterPhase::Failed(why) => {
                p["provisioningState"] = json!("Failed");
                p["status"] = json!({"provisioningError":
                    {"code": "ClusterStartFailed", "message": why}});
            }
        }
    }

    /// The kubeconfig of a credential operation, or `None` where MCLE runs no cluster.
    pub(crate) fn real_credentials(
        &self,
        ctx: &RequestContext,
        op: &str,
        id: &str,
    ) -> Option<Result<OpOutput, CloudError>> {
        let compute = Compute::of(&self.host);
        let key = key(id);
        compute.cluster_status(&ctx.sandbox, &key)?;
        let user = match op {
            "ManagedClusters_ListClusterUserCredentials" => "clusterUser",
            "ManagedClusters_ListClusterAdminCredentials" => "clusterAdmin",
            // Its holder may only read; MCLE issues no restricted credential.
            _ => return Some(Err(CloudError::not_implemented("containerservice", op))),
        };
        let credentials = match compute.cluster_credentials(&ctx.sandbox, &key) {
            Ok(c) => c,
            Err(e) => return Some(Err(e.with_code("OperationNotAllowed"))),
        };
        let name = id.rsplit('/').next().unwrap_or_default();
        let rg = id.split('/').nth(4).unwrap_or_default();
        let yaml = credentials.kubeconfig(
            name,
            &format!("{user}_{rg}_{name}"),
            credentials.certificate_user(),
        );
        let value = base64::engine::general_purpose::STANDARD.encode(yaml);
        Some(Ok(OpOutput::json(
            json!({"kubeconfigs": [{"name": user, "value": value}]}),
        )))
    }
}
