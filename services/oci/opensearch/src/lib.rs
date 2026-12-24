#![forbid(unsafe_code)]
//! OCI Search with OpenSearch: clusters and versions. With a server backend (`--sidecars` or
//! `MCLE_EXTERNAL_OPENSEARCH_URL`) a cluster gets an OpenSearch server that clients connect to
//! directly, as they do to a cluster's private endpoint.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, Kind, Ocids};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static CLUSTER: Kind = Kind::new(
    "OpensearchCluster",
    "OpensearchClusters",
    "opensearchClusterId",
    "opensearchcluster",
    "ACTIVE",
)
.with_tombstone("DELETED");
/// The records of [`Ocids::work_request`], updated when a server has started.
static WORK: Kind = Kind::new(
    "WorkRequest",
    "WorkRequests",
    "workRequestId",
    "workrequest",
    "",
);
const VERSIONS: [&str; 4] = ["2.11.0", "2.15.0", "2.19.1", "3.2.0"];
const WORK_REQUEST: &str = "opc-work-request-id";
/// Where [`Ocids`] keeps clusters.
const RECORDS: &str = "oci.opensearchcluster";
/// What `UpdateOpensearchClusterDetails` may change here.
const UPDATABLE: [&str; 8] = [
    "displayName",
    "securityMode",
    "securityMasterUserName",
    "securityMasterUserPasswordHash",
    "backupPolicy",
    "maintenanceDetails",
    "freeformTags",
    "definedTags",
];

#[derive(Clone)]
struct Clusters {
    ocids: Ocids,
    crud: CrudEngine,
    host: Host,
}

pub struct Opensearch(Clusters);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Opensearch(Clusters {
        ocids: Ocids::new(host),
        crud: CrudEngine::new(host),
        host: host.clone(),
    }))
}

fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

fn accepted(work_request: String) -> OpOutput {
    OpOutput::empty(202).with_header(WORK_REQUEST, work_request)
}

impl Clusters {
    /// Starts a cluster's server in the background; the cluster is `CREATING` until it answers.
    /// `request` names the work request that waits for it.
    fn start(&self, ctx: RequestContext, id: String, request: Option<String>) {
        let clusters = self.clone();
        tokio::spawn(async move {
            let Ok(body) = clusters.ocids.get(&ctx, &CLUSTER, &id) else {
                return;
            };
            let text = |k: &str| body[k].as_str().unwrap_or_default().to_string();
            let (key, version) = (text("_server"), text("softwareVersion"));
            let servers = DbServers::of(&clusters.host);
            let owner = format!("{}/oci/{id}", ctx.sandbox.0);
            let started = if servers.claim(Engine::Opensearch, &owner) {
                let spec = Spec::new(Engine::Opensearch)
                    .version(version)
                    .standard_port();
                servers.ensure(&key, &spec).await
            } else {
                Err(
                    "MCLE: the external OpenSearch server serves one cluster, and another \
                     one has it"
                        .into(),
                )
            };
            let sandbox = ctx.sandbox.clone();
            if !clusters.ocids.alive(&sandbox, &CLUSTER, &id) {
                if let Some(w) = request {
                    let _ = clusters
                        .ocids
                        .update(&ctx, &WORK, &w, &json!({"status": "CANCELED"}));
                }
                servers.release(&key).await;
                return;
            }
            let (patch, status) = match started {
                Ok(server) => {
                    let mut patch = json!({"lifecycleState": "ACTIVE"});
                    if let Some(s) = server {
                        // The API reports no port: a server elsewhere than 9200 names it.
                        let name = if s.port == Engine::Opensearch.port() {
                            s.host.clone()
                        } else {
                            format!("{}:{}", s.host, s.port)
                        };
                        patch["opensearchPrivateIp"] = json!(s.host);
                        patch["opensearchFqdn"] = json!(name);
                    }
                    (patch, "SUCCEEDED")
                }
                Err(e) => (
                    json!({"lifecycleState": "FAILED", "lifecycleDetails": e}),
                    "FAILED",
                ),
            };
            // A failure to store either is a sandbox that is being dropped.
            let _ = clusters.ocids.update(&ctx, &CLUSTER, &id, &patch);
            if let Some(w) = request {
                let done = json!({"status": status, "timeFinished": clusters.ocids.now()});
                let _ = clusters.ocids.update(&ctx, &WORK, &w, &done);
            }
            let ocids = clusters.ocids.clone();
            servers.release_when(key, move || ocids.alive(&sandbox, &CLUSTER, &id));
        });
    }

    fn create(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut body: Map<String, Value> = input.body.as_object().cloned().unwrap_or_default();
        for required in ["displayName", "compartmentId", "softwareVersion"] {
            if body
                .get(required)
                .and_then(Value::as_str)
                .unwrap_or_default()
                == ""
            {
                return Err(ocid::invalid(format!("{required} is required")));
            }
        }
        let version = body["softwareVersion"].as_str().unwrap_or_default();
        if !VERSIONS.contains(&version) {
            return Err(ocid::invalid(format!(
                "Software version {version} is not supported"
            )));
        }
        // Holds a password in plain text in one of its forms, which OCI never returns.
        body.remove("securityMasterUserAuthDetails");
        body.retain(|k, _| !k.starts_with('_') && k != "id" && k != "lifecycleState");
        let id = self.ocids.new_ocid(ctx, CLUSTER.ocid);
        let region = Ocids::region(ctx);
        let suffix = id.rsplit('.').next().unwrap_or_default();
        let suffix = &suffix[suffix.len().saturating_sub(12)..];
        let fqdn =
            |label: &str| format!("{label}-{suffix}.opensearch.{region}.oci.oraclecloud.com");
        let active = DbServers::of(&self.host).active(Engine::Opensearch);
        let storage = body
            .get("dataNodeStorageGB")
            .and_then(Value::as_u64)
            .unwrap_or(50)
            .saturating_mul(
                body.get("dataNodeCount")
                    .and_then(Value::as_u64)
                    .unwrap_or(1),
            );
        for (k, v) in [
            ("id", json!(id)),
            ("timeUpdated", json!(self.ocids.now())),
            ("totalStorageGB", json!(storage)),
            ("opensearchFqdn", json!(fqdn("opensearch"))),
            ("opensearchPrivateIp", json!("10.0.0.10")),
            ("opendashboardFqdn", json!(fqdn("opendashboard"))),
            ("opendashboardPrivateIp", json!("10.0.0.11")),
        ] {
            body.insert(k.into(), v);
        }
        if active {
            body.insert("lifecycleState".into(), json!("CREATING"));
            body.insert(
                "_server".into(),
                json!(format!("{}/oci-opensearch/{id}", ctx.sandbox.0)),
            );
        }
        let cluster = self.ocids.create(ctx, &CLUSTER, body)?;
        let request = self
            .ocids
            .work_request(ctx, &CLUSTER, "CREATED", &cluster)?;
        if active {
            self.ocids
                .update(ctx, &WORK, &request, &json!({"status": "IN_PROGRESS"}))?;
            self.start(ctx.clone(), id, Some(request.clone()));
        }
        Ok(accepted(request))
    }

    async fn serve(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        let id = input.param("opensearchClusterId").unwrap_or_default();
        Ok(match op {
            "CreateOpensearchCluster" => self.create(ctx, input)?,
            "GetOpensearchCluster" => ocid::one(public(self.ocids.get(ctx, &CLUSTER, id)?)),
            "ListOpensearchClusters" => {
                let items: Vec<Value> = self
                    .ocids
                    .list(ctx, &CLUSTER, input)
                    .into_iter()
                    .map(public)
                    .collect();
                OpOutput::json(json!({ "items": items }))
            }
            "UpdateOpensearchCluster" => {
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
                accepted(
                    self.ocids
                        .work_request(ctx, &CLUSTER, "UPDATED", &cluster)?,
                )
            }
            "DeleteOpensearchCluster" => {
                let cluster = self.ocids.get(ctx, &CLUSTER, id)?;
                let gone = self.ocids.delete(ctx, &CLUSTER, id)?;
                if let Some(key) = cluster["_server"].as_str() {
                    DbServers::of(&self.host).release(key).await;
                }
                accepted(self.ocids.work_request(ctx, &CLUSTER, "DELETED", &gone)?)
            }
            "ListOpensearchVersions" => OpOutput::json(json!({
                "items": VERSIONS.map(|v| json!({"version": v})),
            })),
            _ => return Err(CloudError::not_implemented("opensearch", op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Opensearch {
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
        self.0.serve(ctx, meta.name, &input).await
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        let clusters = &self.0;
        let active = DbServers::of(&clusters.host).active(Engine::Opensearch);
        for sb in sandboxes {
            for record in clusters.crud.list(sb, RECORDS, "") {
                if record.body["_server"].is_null() || record.body["lifecycleState"] == "DELETED" {
                    continue;
                }
                let id = record.id.clone();
                let mut body = record.body.clone();
                body["lifecycleState"] = json!(if active { "CREATING" } else { "ACTIVE" });
                if clusters.ocids.put(&context(sb), record, body).is_ok() && active {
                    clusters.start(context(sb), id, None);
                }
            }
        }
    }
}

/// A context for work that has no request: only its sandbox is read.
fn context(sb: &SandboxId) -> RequestContext {
    RequestContext {
        request_id: "restored".into(),
        sandbox: sb.clone(),
        cloud: mcle_sdk::CloudId::OCI,
        service: "opensearch".into(),
        op: "restored".into(),
        principal: mcle_sdk::Principal::anonymous(),
        scope: mcle_sdk::Scope::Oci {
            tenancy: String::new(),
            compartment: String::new(),
            region: String::new(),
        },
        public_base_url: String::new(),
        protocol: "ociRest".into(),
        api_version: None,
    }
}
