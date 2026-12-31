//! Real clusters with `--kubernetes`: what clusters and work requests report of them, their
//! kubeconfig, and how the tokens of `oci ce cluster generate-token` are judged.

use crate::{ContainerEngine, CLUSTER, KINDS};
use base64::Engine as _;
use mcle_cloud_oci::ocid::Ocids;
use mcle_engine_compute::cluster::{ClusterOwner, ClusterPhase, Gateway, NodeLabels};
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_engine_crud::CrudEngine;
use mcle_identity::verify;
use mcle_sdk::{Body, CloudError, Host, OpInput, OpOutput, RequestContext, SandboxId};
use serde_json::{json, Value};
use std::sync::Arc;

const PREFIX: &str = "oci|";
const TOKEN_SECONDS: i64 = 15 * 60;

struct Owner {
    host: Host,
    sandbox: SandboxId,
    id: String,
}

#[async_trait::async_trait]
impl ClusterOwner for Owner {
    fn exists(&self) -> bool {
        Ocids::new(&self.host).alive(&self.sandbox, &KINDS[CLUSTER], &self.id)
    }

    /// The token is a signed request for `/cluster_request/<cluster>`, its signature and date
    /// in the query. Signatures are not verified, as nowhere in MCLE; its key is then asked to
    /// get the cluster.
    async fn authenticate(&self, gateway: Gateway, token: &str) -> Option<String> {
        let url = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token.trim_end_matches('='))
            .ok()?;
        let url = String::from_utf8(url).ok()?;
        let (path, query) = url.split_once('?')?;
        if !path.ends_with(&format!("/cluster_request/{}", self.id)) {
            return None;
        }
        let query = mcle_sdk::util::parse_query(query);
        let get = |k: &str| {
            let found = query.iter().find(|(n, _)| n == k);
            found.map(|(_, v)| v.as_str())
        };
        let (authorization, date) = (get("authorization")?, get("date")?);
        let at = time::OffsetDateTime::parse(date, &time::format_description::well_known::Rfc2822)
            .ok()?;
        let age = time::OffsetDateTime::now_utc() - at;
        if !(-TOKEN_SECONDS..=TOKEN_SECONDS).contains(&age.whole_seconds()) {
            return None;
        }
        let region = self.id.split('.').nth(3)?;
        let headers = [
            (verify::REPLAY_HEADER, verify::replay_marker()),
            ("authorization", authorization),
            ("date", date),
            ("x-mcle-sandbox", self.sandbox.0.as_str()),
        ];
        let status = gateway
            .status(
                "GET",
                &format!("containerengine.{region}.oraclecloud.com"),
                &format!("/20180222/clusters/{}", self.id),
                &headers,
                "",
            )
            .await?;
        (status == 200).then(|| "mcle:oke".to_string())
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

/// MCLE's one node stands for every node pool: it takes their initial labels.
fn node_labels(host: Host, sb: SandboxId, cluster: String) -> Arc<NodeLabels> {
    Arc::new(move || {
        let mut pools = CrudEngine::new(&host).list(&sb, "oci.nodepool", "");
        pools.retain(|p| {
            p.body["clusterId"] == cluster.as_str() && p.body["lifecycleState"] != "DELETED"
        });
        pools.sort_by_key(|p| p.created);
        let initial = pools
            .iter()
            .flat_map(|p| p.body["initialNodeLabels"].as_array().into_iter().flatten());
        initial
            .filter_map(|l| {
                let value = l["value"].as_str().unwrap_or_default();
                Some((l["key"].as_str()?.to_string(), value.to_string()))
            })
            .collect()
    })
}

impl ContainerEngine {
    fn phase(&self, ctx: &RequestContext, id: &str) -> Option<(ClusterPhase, String)> {
        let status = Compute::of(&self.host).cluster_status(&ctx.sandbox, &key(id))?;
        Some((status.phase, status.endpoint))
    }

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

    /// Sets the state and endpoints of the clusters in a response, one or a list.
    pub(crate) fn observe(&self, ctx: &RequestContext, body: &mut Value) {
        if let Some(all) = body.as_array_mut() {
            for cluster in all {
                self.observe_one(ctx, cluster);
            }
        } else {
            self.observe_one(ctx, body);
        }
    }

    fn observe_one(&self, ctx: &RequestContext, c: &mut Value) {
        let Some((phase, endpoint)) = c["id"].as_str().and_then(|id| self.phase(ctx, id)) else {
            return;
        };
        match phase {
            ClusterPhase::Creating => {
                c["lifecycleState"] = json!("CREATING");
                c["endpoints"] = json!({});
            }
            ClusterPhase::Ready => {
                c["lifecycleState"] = json!("ACTIVE");
                c["endpoints"] = json!({"kubernetes": endpoint, "publicEndpoint": endpoint});
            }
            ClusterPhase::Failed(why) => {
                c["lifecycleState"] = json!("FAILED");
                c["lifecycleDetails"] = json!(why);
                c["endpoints"] = json!({});
            }
        }
    }

    /// A cluster's creation is in progress or failed for as long as the cluster is.
    pub(crate) fn observe_work(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
        mut out: OpOutput,
    ) -> OpOutput {
        let Some(Ok(request)) = self.ocids.serve_work_requests(ctx, "GetWorkRequest", input) else {
            return out;
        };
        let Body::Json(request) = request.body else {
            return out;
        };
        if request["operationType"] != "CLUSTER_CREATE" {
            return out;
        }
        let cluster = request["resources"][0]["identifier"].as_str();
        let Some((phase, _)) = cluster.and_then(|c| self.phase(ctx, c)) else {
            return out;
        };
        match (op, phase, &mut out.body) {
            ("GetWorkRequest", ClusterPhase::Creating, Body::Json(b)) => {
                b["status"] = json!("IN_PROGRESS");
                b["percentComplete"] = json!(50.0);
                if let Some(o) = b.as_object_mut() {
                    o.remove("timeFinished");
                }
            }
            ("GetWorkRequest", ClusterPhase::Failed(_), Body::Json(b)) => {
                b["status"] = json!("FAILED");
            }
            ("ListWorkRequestErrors", ClusterPhase::Failed(why), Body::Json(b)) => {
                *b = json!([{"code": "InternalError", "message": why,
                    "timestamp": request["timeAccepted"]}]);
            }
            _ => {}
        }
        out
    }

    /// The kubeconfig of a cluster MCLE runs, or `None` where it runs none.
    pub(crate) fn real_kubeconfig(
        &self,
        ctx: &RequestContext,
        id: &str,
    ) -> Option<Result<String, CloudError>> {
        let compute = Compute::of(&self.host);
        let key = key(id);
        compute.cluster_status(&ctx.sandbox, &key)?;
        let credentials = match compute.cluster_credentials(&ctx.sandbox, &key) {
            Ok(c) => c,
            Err(e) => return Some(Err(e.with_code("IncorrectState"))),
        };
        let short = &id[id.len().saturating_sub(11)..];
        let region = Ocids::region(ctx);
        let auth = json!({"exec": {
            "apiVersion": "client.authentication.k8s.io/v1beta1",
            "command": "oci",
            "args": ["ce", "cluster", "generate-token", "--cluster-id", id, "--region", region],
        }});
        Some(Ok(credentials.kubeconfig(
            &format!("cluster-{short}"),
            &format!("user-{short}"),
            auth,
        )))
    }
}
