#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extras;
mod kubernetes;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const CLUSTER: usize = 0;
const POOL: usize = 1;
const VIRTUAL_POOL: usize = 2;
const ADDON: usize = 3;

/// Kubernetes versions clusters and node pools may run.
const VERSIONS: [&str; 3] = ["v1.31.10", "v1.32.1", "v1.33.1"];

/// Core records clusters and node pools are placed against.
static VCN: Kind = Kind::new("Vcn", "Vcns", "vcnId", "vcn", "AVAILABLE");
static SUBNET: Kind = Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE");

static KINDS: [Kind; 4] = [
    Kind::new("Cluster", "Clusters", "clusterId", "cluster", "ACTIVE")
        .with_entity("cluster")
        .with_noun_first()
        .with_tombstone("DELETED"),
    Kind::new("NodePool", "NodePools", "nodePoolId", "nodepool", "ACTIVE")
        .with_entity("nodepool")
        .with_noun_first()
        .with_tombstone("DELETED"),
    Kind::new(
        "VirtualNodePool",
        "VirtualNodePools",
        "virtualNodePoolId",
        "virtualnodepool",
        "ACTIVE",
    )
    .with_entity("virtualnodepool")
    .with_noun_first()
    .with_tombstone("DELETED"),
    Kind::new("Addon", "Addons", "addonId", "clusteraddon", "ACTIVE"),
];

/// Kubernetes Engine: clusters and their node pools.
pub struct ContainerEngine {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(ContainerEngine {
        ocids: Ocids::new(host),
        host: host.clone(),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Cluster" => defaults(
            b,
            json!({"type": "BASIC_CLUSTER", "availableKubernetesUpgrades": [], "imagePolicyConfig": {"isPolicyEnabled": false, "keyDetails": []}, "kmsKeyId": null, "lifecycleDetails": null}),
        ),
        "NodePool" => defaults(
            b,
            json!({"initialNodeLabels": [], "nodeMetadata": {}, "sshPublicKey": "", "quantityPerSubnet": 0, "subnetIds": [], "nodeEvictionNodePoolSettings": null, "nodePoolCyclingDetails": null, "lifecycleDetails": null}),
        ),
        _ => {}
    }
    Ok(())
}

fn kubeconfig(c: &Value) -> String {
    let id = c["id"].as_str().unwrap_or_default();
    let server = c["endpoints"]["kubernetes"].as_str().unwrap_or_default();
    let short = &id[id.len().saturating_sub(11)..];
    format!(
        "apiVersion: v1\nkind: Config\nclusters:\n- name: cluster-{short}\n  cluster:\n    server: https://{server}\n\
         contexts:\n- name: context-{short}\n  context:\n    cluster: cluster-{short}\n    user: user-{short}\n\
         current-context: context-{short}\nusers:\n- name: user-{short}\n  user:\n    exec:\n\
         \x20     apiVersion: client.authentication.k8s.io/v1beta1\n      command: oci\n\
         \x20     args: [ce, cluster, generate-token, --cluster-id, {id}]\n"
    )
}

impl ContainerEngine {
    fn prepare_cluster(&self, ctx: &RequestContext, b: &mut Value) -> Result<(), CloudError> {
        self.ocids
            .get(ctx, &VCN, b["vcnId"].as_str().unwrap_or_default())?;
        let version = b["kubernetesVersion"].as_str().unwrap_or_default();
        if !VERSIONS.contains(&version) {
            return Err(ocid::invalid(format!(
                "Kubernetes version {version} is not supported"
            )));
        }
        let id = self.ocids.new_ocid(ctx, KINDS[CLUSTER].ocid);
        let region = Ocids::region(ctx);
        let short = &id[id.len() - 11..];
        let public = b["endpointConfig"]["isPublicIpEnabled"] == true;
        let mut endpoints = json!({
            "kubernetes": format!("c{short}.{region}.clusters.oci.oraclecloud.com:6443"),
            "privateEndpoint": "10.0.0.2:6443",
            "vcnHostnameEndpoint": format!("c{short}.{region}.clusters.oci.oraclecloud.com:6443"),
        });
        if public {
            endpoints["publicEndpoint"] = json!("203.0.113.100:6443");
        }
        let mut options = b["options"].as_object().cloned().unwrap_or_default();
        defaults(
            &mut options,
            json!({
                "serviceLbSubnetIds": [],
                "kubernetesNetworkConfig": {"podsCidr": "10.244.0.0/16", "servicesCidr": "10.96.0.0/16"},
                "addOns": {"isKubernetesDashboardEnabled": false, "isTillerEnabled": false},
                "admissionControllerOptions": {"isPodSecurityPolicyEnabled": false},
                "persistentVolumeConfig": {"freeformTags": {}, "definedTags": {}},
                "serviceLbConfig": {"freeformTags": {}, "definedTags": {}, "backendNsgIds": []},
                "ipFamilies": ["IPv4"],
                "openIdConnectTokenAuthenticationConfig": null,
                "openIdConnectDiscovery": null,
            }),
        );
        let m = b
            .as_object_mut()
            .ok_or_else(|| ocid::invalid("body must be an object"))?;
        m.insert("id".into(), json!(id));
        m.insert("endpoints".into(), endpoints);
        m.insert("options".into(), Value::Object(options));
        m.insert(
            "metadata".into(),
            json!({"timeCreated": self.ocids.now(), "createdByUserId": "ocid1.user.oc1..mcle"}),
        );
        defaults(
            m,
            json!({"clusterPodNetworkOptions": [{"cniType": "FLANNEL_OVERLAY"}], "endpointConfig": null}),
        );
        Ok(())
    }

    fn prepare_pool(&self, ctx: &RequestContext, b: &mut Value) -> Result<(), CloudError> {
        let cluster = self.ocids.inherit(
            ctx,
            &KINDS[CLUSTER],
            b,
            "clusterId",
            &["compartmentId", "kubernetesVersion"],
        )?;
        let id = self.ocids.new_ocid(ctx, KINDS[POOL].ocid);
        let size = b["nodeConfigDetails"]["size"].as_u64().unwrap_or(0);
        // A node record is built per unit of size; 5000 is the service's cluster limit.
        if size > 5000 {
            return Err(CloudError::invalid(
                "nodeConfigDetails.size must be at most 5000",
            ));
        }
        let placements = b["nodeConfigDetails"]["placementConfigs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        for p in &placements {
            self.ocids
                .get(ctx, &SUBNET, p["subnetId"].as_str().unwrap_or_default())?;
        }
        let nodes: Vec<Value> = (0..size)
            .map(|i| {
                let p = placements
                    .get(i as usize % placements.len().max(1))
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({
                    "id": self.ocids.new_ocid(ctx, "instance"),
                    "name": format!("oke-{}-{i}", &id[id.len() - 11..]),
                    "availabilityDomain": p["availabilityDomain"],
                    "subnetId": p["subnetId"],
                    "faultDomain": format!("FAULT-DOMAIN-{}", i % 3 + 1),
                    "privateIp": format!("10.0.10.{}", 10 + i),
                    "publicIp": null,
                    "nodePoolId": id,
                    "kubernetesVersion": b["kubernetesVersion"],
                    "lifecycleState": "ACTIVE",
                    "lifecycleDetails": null,
                    "nodeError": null,
                    "freeformTags": {},
                    "definedTags": {},
                })
            })
            .collect();
        let mut source = b["nodeSourceDetails"].clone();
        if !source.is_null() {
            source["sourceName"] = json!("Oracle-Linux-8.10-2026.10.31-0-OKE-1.33.1");
        }
        let m = b
            .as_object_mut()
            .ok_or_else(|| ocid::invalid("body must be an object"))?;
        m.insert("id".into(), json!(id));
        m.insert("nodes".into(), json!(nodes));
        m.insert("nodeSource".into(), source);
        m.insert("clusterId".into(), cluster["id"].clone());
        Ok(())
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.extras(ctx, op, input) {
            return out;
        }
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out.map(|out| self.observe_work(ctx, op, input, out));
        }
        let mut input = input.clone();
        match op {
            "CreateVirtualNodePool" => {
                self.ocids.inherit(
                    ctx,
                    &KINDS[CLUSTER],
                    &mut input.body,
                    "clusterId",
                    &["compartmentId", "kubernetesVersion"],
                )?;
            }
            "CreateCluster" => self.prepare_cluster(ctx, &mut input.body)?,
            "CreateNodePool" => self.prepare_pool(ctx, &mut input.body)?,
            "DeleteCluster" => {
                let id = input.param("clusterId").unwrap_or_default();
                for kind in [POOL, VIRTUAL_POOL, ADDON] {
                    for child in self.ocids.all(ctx, &KINDS[kind], None) {
                        if child["clusterId"] == id && child["lifecycleState"] != "DELETED" {
                            let cid = child["id"].as_str().unwrap_or_default();
                            self.ocids.delete(ctx, &KINDS[kind], cid)?;
                        }
                    }
                }
            }
            "GetClusterOptions" => {
                return Ok(OpOutput::json(json!({
                    "kubernetesVersions": VERSIONS,
                    "clusterPodNetworkOptions": [{"cniType": "FLANNEL_OVERLAY"}, {"cniType": "OCI_VCN_IP_NATIVE"}],
                })))
            }
            "GetNodePoolOptions" => {
                let region = Ocids::region(ctx);
                return Ok(OpOutput::json(json!({
                    "kubernetesVersions": VERSIONS,
                    "shapes": ["VM.Standard.E4.Flex", "VM.Standard.E5.Flex", "VM.Standard.A1.Flex"],
                    "images": [],
                    "sources": [{
                        "sourceType": "IMAGE",
                        "sourceName": "Oracle-Linux-8.10-2026.10.31-0-OKE-1.33.1",
                        "imageId": format!("ocid1.image.oc1.{region}.{}", "k".repeat(60)),
                    }],
                })));
            }
            "CreateKubeconfig" => {
                let id = input.param("clusterId").unwrap_or_default();
                let c = self.ocids.get(ctx, &KINDS[CLUSTER], id)?;
                let data = match self.real_kubeconfig(ctx, id) {
                    Some(real) => real?,
                    None => kubeconfig(&c),
                };
                return Ok(OpOutput {
                    status: 200,
                    headers: Vec::new(),
                    body: Body::Text {
                        content_type: "application/yaml".into(),
                        data,
                    },
                });
            }
            _ => {}
        }
        let mut out = self
            .ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("containerengine", op)))?;
        match op {
            "CreateCluster" => {
                if let Body::Json(c) = &out.body {
                    self.start_cluster(ctx, c["id"].as_str().unwrap_or_default());
                }
            }
            "DeleteCluster" => {
                self.stop_cluster(ctx, input.param("clusterId").unwrap_or_default());
            }
            _ => {}
        }
        if let (
            "CreateCluster" | "GetCluster" | "ListClusters" | "UpdateCluster",
            Body::Json(body),
        ) = (op, &mut out.body)
        {
            self.observe(ctx, body);
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ServiceFacade for ContainerEngine {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn restored(&self, sandboxes: &[SandboxId]) {
        self.resume_clusters(sandboxes);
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
        self.handle(ctx, meta.name, &input)
    }
}
