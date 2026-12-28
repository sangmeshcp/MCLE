//! Cluster add-ons, virtual node listing and single node deletion.

use crate::{ContainerEngine, ADDON, CLUSTER, KINDS, POOL, VIRTUAL_POOL};
use mcle_cloud_oci::ocid::{self, WORK_REQUEST};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext};
use serde_json::{json, Map, Value};

/// Add-ons that can be installed, with the version installed when none is asked for.
const ADDONS: [(&str, &str); 4] = [
    ("CertManager", "v1.17.2"),
    ("ClusterAutoscaler", "v1.32.0"),
    ("KubernetesDashboard", "v2.7.0"),
    ("MetricsServer", "v0.7.2"),
];

/// An add-on record with the version that is running.
fn installed(mut addon: Value) -> Value {
    let default = ADDONS.iter().find(|(n, _)| addon["name"] == *n);
    addon["currentInstalledVersion"] = match &addon["version"] {
        Value::Null => json!(default.map(|(_, v)| *v)),
        pinned => pinned.clone(),
    };
    addon
}

impl ContainerEngine {
    pub(crate) fn extras(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Option<Result<OpOutput, CloudError>> {
        Some(match op {
            "ListAddonOptions" => Ok(OpOutput::json(json!(ADDONS
                .iter()
                .filter(|(n, _)| input.query("addonName").is_none_or(|q| q == *n))
                .map(
                    |(n, v)| json!({"name": n, "lifecycleState": "ACTIVE", "isEssential": false,
                    "versions": [{"versionNumber": v, "status": "ACTIVE"}]})
                )
                .collect::<Vec<_>>()))),
            "InstallAddon" => self.install_addon(ctx, input),
            "GetAddon" => self.addon(ctx, input).map(|a| OpOutput::json(installed(a))),
            "ListAddons" => self.cluster_id(ctx, input).map(|cluster| {
                let list: Vec<Value> = self
                    .addons(ctx, &cluster)
                    .into_iter()
                    .map(installed)
                    .collect();
                OpOutput::json(json!(list))
            }),
            "UpdateAddon" => self.addon(ctx, input).and_then(|addon| {
                let mut patch = Map::new();
                for field in ["version", "configurations"] {
                    patch.insert(field.into(), input.body[field].clone());
                }
                let id = addon["id"].as_str().unwrap_or_default();
                self.ocids
                    .update(ctx, &KINDS[ADDON], id, &Value::Object(patch))?;
                self.cluster_work(ctx, input, "UPDATED")
            }),
            "DisableAddon" => self.addon(ctx, input).and_then(|addon| {
                let id = addon["id"].as_str().unwrap_or_default();
                self.ocids.delete(ctx, &KINDS[ADDON], id)?;
                self.cluster_work(ctx, input, "UPDATED")
            }),
            "ListWorkRequests" => match input.query("compartmentId") {
                Some(c) => Ok(OpOutput::json(json!(self
                    .ocids
                    .work_requests(ctx, Some(c))))),
                None => Err(ocid::invalid("compartmentId is required")),
            },
            "ListVirtualNodes" => self.virtual_nodes(ctx, input),
            "DeleteNode" => self.delete_node(ctx, input),
            _ => return None,
        })
    }

    fn cluster_id(&self, ctx: &RequestContext, input: &OpInput) -> Result<String, CloudError> {
        let id = input.param("clusterId").unwrap_or_default();
        self.ocids.get(ctx, &KINDS[CLUSTER], id)?;
        Ok(id.to_string())
    }

    fn addons(&self, ctx: &RequestContext, cluster: &str) -> Vec<Value> {
        self.ocids
            .all(ctx, &KINDS[ADDON], None)
            .into_iter()
            .filter(|a| a["clusterId"] == cluster && a["lifecycleState"] != "DELETED")
            .collect()
    }

    fn addon(&self, ctx: &RequestContext, input: &OpInput) -> Result<Value, CloudError> {
        let cluster = self.cluster_id(ctx, input)?;
        let name = input.param("addonName").unwrap_or_default();
        self.addons(ctx, &cluster)
            .into_iter()
            .find(|a| a["name"] == name)
            .ok_or_else(|| ocid::not_found("Addon", name))
    }

    fn cluster_work(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        action: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("clusterId").unwrap_or_default();
        let cluster = self.ocids.get(ctx, &KINDS[CLUSTER], id)?;
        let wr = self
            .ocids
            .work_request(ctx, &KINDS[CLUSTER], action, &cluster)?;
        Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
    }

    fn install_addon(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let cluster = self.cluster_id(ctx, input)?;
        let name = input.body["addonName"].as_str().unwrap_or_default();
        if !ADDONS.iter().any(|(n, _)| *n == name) {
            return Err(ocid::invalid(format!("Add-on {name} is not supported")));
        }
        if self.addons(ctx, &cluster).iter().any(|a| a["name"] == name) {
            return Err(ocid::conflict(format!(
                "Add-on {name} is already installed"
            )));
        }
        let record = json!({
            "name": name,
            "clusterId": cluster,
            // Null unless a version is pinned; the service then keeps the add-on current.
            "version": input.body["version"],
            "configurations": input.body["configurations"].as_array().cloned().unwrap_or_default(),
            "addonError": null,
        });
        let record = record.as_object().cloned().unwrap_or_default();
        self.ocids.create(ctx, &KINDS[ADDON], record)?;
        self.cluster_work(ctx, input, "UPDATED")
    }

    fn virtual_nodes(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let id = input.param("virtualNodePoolId").unwrap_or_default();
        let pool = self.ocids.get(ctx, &KINDS[VIRTUAL_POOL], id)?;
        // Bounded as node pools are.
        let size = pool["size"].as_u64().unwrap_or(0).min(5000);
        let nodes: Vec<Value> = (0..size)
            .map(|i| {
                json!({
                    "id": format!("{}-node{i}", id.replace(".virtualnodepool.", ".virtualnode.")),
                    "displayName": format!("virtual-node-{i}"),
                    "virtualNodePoolId": id,
                    "kubernetesVersion": pool["kubernetesVersion"],
                    "lifecycleState": "ACTIVE",
                    "freeformTags": {},
                    "definedTags": {},
                })
            })
            .collect();
        Ok(OpOutput::json(json!(nodes)))
    }

    fn delete_node(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let pool_id = input.param("nodePoolId").unwrap_or_default();
        let node = input.param("nodeId").unwrap_or_default();
        let decrement = input.query("isDecrementSize") != Some("false");
        let (pool, ()) = self.ocids.modify(ctx, &KINDS[POOL], pool_id, |pool| {
            let nodes = pool["nodes"].as_array().cloned().unwrap_or_default();
            let Some(at) = nodes.iter().position(|n| n["id"] == node) else {
                return Err(ocid::not_found("Node", node));
            };
            let mut nodes = nodes;
            if decrement {
                nodes.remove(at);
                pool["nodeConfigDetails"]["size"] = json!(nodes.len());
            } else {
                // Without a smaller size the pool replaces the node.
                nodes[at]["id"] = json!(self.ocids.new_ocid(ctx, "instance"));
            }
            pool["nodes"] = json!(nodes);
            Ok(())
        })?;
        let wr = self
            .ocids
            .work_request(ctx, &KINDS[POOL], "UPDATED", &pool)?;
        Ok(OpOutput::empty(202).with_header(WORK_REQUEST, wr))
    }
}
