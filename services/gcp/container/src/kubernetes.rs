//! Real clusters with `--kubernetes`: what clusters and operations report of them, and how the
//! access tokens of `gke-gcloud-auth-plugin` are judged.

use crate::{Container, BASE, CLUSTER};
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway, NodeLabels};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{Host, OpInput, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

const PREFIX: &str = "gcp|";

struct Owner {
    host: Host,
    sandbox: SandboxId,
    /// `projects/p/locations/l/clusters/c`.
    name: String,
}

#[async_trait::async_trait]
impl ClusterOwner for Owner {
    fn exists(&self) -> bool {
        let engine = CrudEngine::new(&self.host);
        engine.get(&self.sandbox, CLUSTER, &self.name).is_some()
    }

    /// The token is a Google access token, whose holder is asked to get the cluster.
    async fn authenticate(&self, gateway: Gateway, token: &str) -> Option<String> {
        let authorization = format!("Bearer {token}");
        let headers = [
            ("authorization", authorization.as_str()),
            ("x-mcle-sandbox", self.sandbox.0.as_str()),
        ];
        let status = gateway
            .status(
                "GET",
                "container.googleapis.com",
                &format!("/v1/{}", self.name),
                &headers,
                "",
            )
            .await?;
        (status == 200).then(|| "mcle:gke".to_string())
    }
}

fn key(name: &str) -> String {
    format!("{PREFIX}{name}")
}

fn start(host: &Host, sandbox: &SandboxId, name: &str) {
    let owner = Arc::new(Owner {
        host: host.clone(),
        sandbox: sandbox.clone(),
        name: name.into(),
    });
    let compute = Compute::of(host);
    compute.create_cluster(sandbox, &key(name), json!({"name": name}), owner);
    let labels = node_labels(host.clone(), sandbox.clone(), name.into());
    compute.label_nodes(sandbox, &key(name), labels);
}

/// MCLE's one node stands for every node pool: it takes their labels, and the name of the
/// first pool.
fn node_labels(host: Host, sb: SandboxId, cluster: String) -> Arc<NodeLabels> {
    Arc::new(move || {
        let Some(rec) = CrudEngine::new(&host).get(&sb, CLUSTER, &cluster) else {
            return BTreeMap::new();
        };
        let mut labels = BTreeMap::new();
        let pools = rec.body["nodePools"].as_array();
        for p in pools.into_iter().flatten() {
            for (k, v) in p["config"]["labels"].as_object().into_iter().flatten() {
                labels.insert(k.clone(), v.as_str().unwrap_or_default().to_string());
            }
        }
        if let Some(first) = pools.and_then(|p| p.first()?["name"].as_str()) {
            labels.insert("cloud.google.com/gke-nodepool".into(), first.into());
        }
        labels
    })
}

/// The cluster an operation or a cluster document names in its link.
fn linked(v: &Value, field: &str) -> Option<String> {
    v[field]
        .as_str()
        .and_then(|l| l.strip_prefix(BASE))
        .map(String::from)
}

impl Container {
    /// Starts and stops clusters with their records, and reports their state.
    pub(crate) fn kubernetes(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        out: &mut Value,
    ) {
        let compute = Compute::of(&self.host);
        if !compute.kubernetes() {
            return;
        }
        match op.strip_prefix("projects.locations.").unwrap_or(op) {
            "clusters.create" => {
                if let Some(name) = linked(out, "targetLink") {
                    start(&self.host, &ctx.sandbox, &name);
                }
                self.observe_operation(ctx, out);
            }
            "clusters.delete" => {
                compute.delete_cluster(&ctx.sandbox, &key(&Self::cluster_key(input)));
            }
            "clusters.get" => self.observe_cluster(ctx, out),
            "clusters.list" => {
                for c in out["clusters"].as_array_mut().into_iter().flatten() {
                    self.observe_cluster(ctx, c);
                }
            }
            "operations.get" => self.observe_operation(ctx, out),
            "operations.list" => {
                for o in out["operations"].as_array_mut().into_iter().flatten() {
                    self.observe_operation(ctx, o);
                }
            }
            _ => {}
        }
    }

    fn phase(&self, ctx: &RequestContext, name: &str) -> Option<(ClusterPhase, String, String)> {
        let status = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key(name))?;
        Some((status.phase, status.endpoint, status.ca))
    }

    fn observe_cluster(&self, ctx: &RequestContext, c: &mut Value) {
        let Some((phase, endpoint, ca)) =
            linked(c, "selfLink").and_then(|name| self.phase(ctx, &name))
        else {
            return;
        };
        c["endpoint"] = json!(endpoint);
        c["masterAuth"] = json!({});
        match phase {
            ClusterPhase::Creating => c["status"] = json!("PROVISIONING"),
            ClusterPhase::Ready => {
                c["status"] = json!("RUNNING");
                c["masterAuth"] = json!({"clusterCaCertificate": ca});
            }
            ClusterPhase::Failed(why) => {
                c["status"] = json!("ERROR");
                c["statusMessage"] = json!(why);
            }
        }
    }

    fn observe_operation(&self, ctx: &RequestContext, o: &mut Value) {
        if o["operationType"] != "CREATE_CLUSTER" {
            return;
        }
        let Some((phase, ..)) = linked(o, "targetLink").and_then(|name| self.phase(ctx, &name))
        else {
            return;
        };
        match phase {
            ClusterPhase::Creating => {
                o["status"] = json!("RUNNING");
                if let Some(map) = o.as_object_mut() {
                    map.remove("endTime");
                }
            }
            ClusterPhase::Failed(why) => {
                o["statusMessage"] = json!(why);
                o["error"] = json!({"code": 13, "message": why});
            }
            ClusterPhase::Ready => {}
        }
    }

    pub(crate) fn resume_clusters(&self, sandboxes: &[SandboxId]) {
        let compute = Compute::of(&self.host);
        if !compute.kubernetes() {
            return;
        }
        for sb in sandboxes {
            for (_, data) in compute.desired_clusters(sb, PREFIX) {
                if let Some(name) = data["name"].as_str() {
                    start(&self.host, sb, name);
                }
            }
        }
    }
}
