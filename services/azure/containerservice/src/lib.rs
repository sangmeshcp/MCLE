#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod kubernetes;

use base64::Engine as _;
use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_cloud_azure::DEFAULT_TENANT;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

const CLUSTER: &str = "managed_cluster";
const MAINTENANCE: &str = "maintenance_configuration";

/// Generic ARM CRUD for managed clusters. A cluster gets its API server FQDN, node
/// resource group and kubelet identity; its agent pools are both inline profiles and
/// child resources; credentials come back as kubeconfigs.
pub struct ContainerService {
    generic: GenericCrudFacade,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ContainerService {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        host: host.clone(),
    })
}

fn not_found(cluster: &str) -> CloudError {
    CloudError::not_found(format!(
        "The Resource 'Microsoft.ContainerService/managedClusters/{}' was not found.",
        cluster.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

/// `<cluster id>` and the agent pool name of `<cluster>/agentPools[/<name>]`.
fn pool_path(id: &str) -> (String, Option<String>) {
    let segs: Vec<&str> = id.split('/').collect();
    match segs
        .iter()
        .position(|s| s.eq_ignore_ascii_case("agentPools"))
    {
        Some(i) => (segs[..i].join("/"), segs.get(i + 1).map(|s| s.to_string())),
        None => (id.to_string(), None),
    }
}

fn fill(v: &mut Value, k: &str, default: Value) {
    if v[k].is_null() {
        v[k] = default;
    }
}

/// Defaults and observed state for an agent pool profile.
fn shape_pool(p: &mut Value, version: &str, first: bool) {
    fill(p, "count", json!(1));
    fill(p, "osType", json!("Linux"));
    fill(p, "osSKU", json!("Ubuntu"));
    fill(p, "osDiskSizeGB", json!(128));
    fill(p, "osDiskType", json!("Managed"));
    fill(p, "kubeletDiskType", json!("OS"));
    fill(p, "maxPods", json!(250));
    fill(p, "type", json!("VirtualMachineScaleSets"));
    fill(p, "mode", json!(if first { "System" } else { "User" }));
    fill(p, "scaleDownMode", json!("Delete"));
    fill(p, "enableAutoScaling", json!(false));
    fill(p, "enableNodePublicIP", json!(false));
    fill(p, "enableEncryptionAtHost", json!(false));
    fill(p, "enableUltraSSD", json!(false));
    fill(p, "enableFIPS", json!(false));
    fill(p, "orchestratorVersion", json!(version));
    p["currentOrchestratorVersion"] = p["orchestratorVersion"].clone();
    p["nodeImageVersion"] = json!("AKSUbuntu-2204gen2containerd-202607.01.0");
    p["provisioningState"] = json!("Succeeded");
    p["powerState"] = json!({"code": "Running"});
}

fn kubeconfig(cluster: &str, fqdn: &str, user: &str) -> Value {
    let name = cluster.rsplit('/').next().unwrap_or_default();
    let rg = cluster.split('/').nth(4).unwrap_or_default();
    let ca = key(&format!("{cluster}#ca"), 1);
    let token = key(&format!("{cluster}#{user}"), 2)
        .bytes()
        .map(|b| format!("{b:02x}"))
        .take(32)
        .collect::<String>();
    let yaml = format!(
        "apiVersion: v1\nclusters:\n- cluster:\n    certificate-authority-data: {ca}\n    server: https://{fqdn}:443\n  name: {name}\ncontexts:\n- context:\n    cluster: {name}\n    user: {user}_{rg}_{name}\n  name: {name}\ncurrent-context: {name}\nkind: Config\npreferences: {{}}\nusers:\n- name: {user}_{rg}_{name}\n  user:\n    token: {token}\n"
    );
    json!({"kubeconfigs": [{"name": user,
        "value": base64::engine::general_purpose::STANDARD.encode(yaml)}]})
}

impl ContainerService {
    fn cluster(&self, ctx: &RequestContext, id: &str) -> Result<mcle_sdk::CrudRecord, CloudError> {
        self.generic
            .engine()
            .get(&ctx.sandbox, CLUSTER, &id.to_ascii_lowercase())
            .ok_or_else(|| not_found(id))
    }

    /// Fill in what AKS computes for a cluster after it is written.
    fn shape(
        &self,
        ctx: &RequestContext,
        id: &str,
        previous: Option<&Value>,
    ) -> Result<Option<Value>, CloudError> {
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let Some(rec) = engine.get(sb, CLUSTER, &id.to_ascii_lowercase()) else {
            return Ok(None);
        };
        let mut body = rec.body.clone();
        let display = body["id"].as_str().unwrap_or(id).to_string();
        let name = display.rsplit('/').next().unwrap_or_default().to_string();
        let rg = display.split('/').nth(4).unwrap_or_default().to_string();
        let sub = display.split('/').nth(2).unwrap_or_default().to_string();
        let location = body["location"].as_str().unwrap_or("eastus").to_string();
        let kept = |path: &[&str]| {
            let mut v = previous?;
            for k in path {
                v = v.get(*k)?;
            }
            v.as_str().map(String::from)
        };
        let uuid = |path: &[&str]| kept(path).unwrap_or_else(|| self.host.ids.uuid().to_string());
        if body["identity"]["type"]
            .as_str()
            .is_some_and(|t| t.contains("SystemAssigned"))
        {
            body["identity"]["principalId"] = json!(uuid(&["identity", "principalId"]));
            body["identity"]["tenantId"] = json!(DEFAULT_TENANT);
        }
        let p = &mut body["properties"];
        let prefix = p["dnsPrefix"].as_str().unwrap_or(&name).to_string();
        let hash: String = key(&display.to_ascii_lowercase(), 7)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase();
        let fqdn = format!("{prefix}-{hash}.hcp.{location}.azmk8s.io");
        p["fqdn"] = json!(fqdn);
        p["azurePortalFQDN"] = json!(format!("{prefix}-{hash}.portal.hcp.{location}.azmk8s.io"));
        let version = p["kubernetesVersion"]
            .as_str()
            .unwrap_or("1.33")
            .to_string();
        p["currentKubernetesVersion"] = json!(version);
        let node_rg = p["nodeResourceGroup"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| format!("MC_{rg}_{name}_{location}"));
        p["nodeResourceGroup"] = json!(node_rg);
        p["identityProfile"]["kubeletidentity"] = json!({
            "resourceId": format!("/subscriptions/{sub}/resourcegroups/{node_rg}/providers/Microsoft.ManagedIdentity/userAssignedIdentities/{name}-agentpool"),
            "clientId": uuid(&["properties", "identityProfile", "kubeletidentity", "clientId"]),
            "objectId": uuid(&["properties", "identityProfile", "kubeletidentity", "objectId"]),
        });
        if let Some(pools) = p["agentPoolProfiles"].as_array_mut() {
            for (i, pool) in pools.iter_mut().enumerate() {
                shape_pool(pool, &version, i == 0);
            }
        }
        Ok(Some(engine.replace(sb, rec, body)?.body))
    }

    fn agent_pool(
        &self,
        ctx: &RequestContext,
        verb: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let (cluster_id, name) = pool_path(id);
        let rec = self.cluster(ctx, &cluster_id)?;
        let display = rec.body["id"].as_str().unwrap_or(&cluster_id).to_string();
        let pools = rec.body["properties"]["agentPoolProfiles"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let view = |p: &Value| {
            let n = p["name"].as_str().unwrap_or_default();
            let mut props = p.clone();
            if let Some(o) = props.as_object_mut() {
                o.remove("name");
            }
            json!({"id": format!("{display}/agentPools/{n}"), "name": n,
                "type": "Microsoft.ContainerService/managedClusters/agentPools", "properties": props})
        };
        let pos = |n: &str| {
            pools.iter().position(|p| {
                p["name"]
                    .as_str()
                    .is_some_and(|x| x.eq_ignore_ascii_case(n))
            })
        };
        match (verb, name) {
            ("list", _) => Ok(OpOutput::json(
                json!({"value": pools.iter().map(view).collect::<Vec<_>>()}),
            )),
            ("get", Some(n)) => pos(&n)
                .map(|i| OpOutput::json(view(&pools[i])))
                .ok_or_else(|| not_found(&format!("{display}/agentPools/{n}"))),
            ("put", Some(n)) => {
                let version = rec.body["properties"]["kubernetesVersion"]
                    .as_str()
                    .unwrap_or("1.33")
                    .to_string();
                let mut pool = input.body["properties"].clone();
                if !pool.is_object() {
                    pool = json!({});
                }
                pool["name"] = json!(n);
                shape_pool(&mut pool, &version, false);
                let mut pools = pools.clone();
                let created = match pos(&n) {
                    Some(i) => {
                        pools[i] = pool.clone();
                        false
                    }
                    None => {
                        pools.push(pool.clone());
                        true
                    }
                };
                let mut body = rec.body.clone();
                body["properties"]["agentPoolProfiles"] = Value::Array(pools);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                Ok(OpOutput::json_status(
                    if created { 201 } else { 200 },
                    view(&pool),
                ))
            }
            ("delete", Some(n)) => {
                let Some(i) = pos(&n) else {
                    return Ok(OpOutput::empty(204));
                };
                let mut pools = pools.clone();
                pools.remove(i);
                let mut body = rec.body.clone();
                body["properties"]["agentPoolProfiles"] = Value::Array(pools);
                self.generic.engine().replace(&ctx.sandbox, rec, body)?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(CloudError::invalid("bad agent pool path")),
        }
    }

    fn custom(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(verb) = name.strip_prefix("AgentPools_") {
            let verb = match verb {
                "CreateOrUpdate" => "put",
                "Get" => "get",
                "List" => "list",
                _ => "delete",
            };
            return self.agent_pool(ctx, verb, id, input);
        }
        let cluster = id.rsplit_once('/').map(|(c, _)| c).unwrap_or_default();
        let rec = self.cluster(ctx, cluster)?;
        let fqdn = rec.body["properties"]["fqdn"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let display = rec.body["id"].as_str().unwrap_or(cluster).to_string();
        if name.ends_with("Credentials") {
            if let Some(out) = self.real_credentials(ctx, name, &display) {
                return out;
            }
        }
        let state = match name {
            "ManagedClusters_ListClusterUserCredentials" => {
                return Ok(OpOutput::json(kubeconfig(&display, &fqdn, "clusterUser")))
            }
            "ManagedClusters_ListClusterAdminCredentials" => {
                return Ok(OpOutput::json(kubeconfig(&display, &fqdn, "clusterAdmin")))
            }
            "ManagedClusters_ListClusterMonitoringUserCredentials" => {
                return Ok(OpOutput::json(kubeconfig(
                    &display,
                    &fqdn,
                    "clusterMonitoringUser",
                )))
            }
            "ManagedClusters_Start" => "Running",
            "ManagedClusters_Stop" => "Stopped",
            _ => return Err(CloudError::not_implemented("containerservice", name)),
        };
        let mut body = rec.body.clone();
        body["properties"]["powerState"] = json!({"code": state});
        if let Some(pools) = body["properties"]["agentPoolProfiles"].as_array_mut() {
            for p in pools {
                p["powerState"] = json!({"code": state});
            }
        }
        self.generic.engine().replace(&ctx.sandbox, rec, body)?;
        Ok(OpOutput::empty(204))
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for ContainerService {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &id, &input);
        };
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if binding.resource == MAINTENANCE {
            let lower = id.to_ascii_lowercase();
            let cut = lower
                .find("/maintenanceconfigurations")
                .unwrap_or(lower.len());
            self.cluster(ctx, &id[..cut])?;
        }
        let previous = engine
            .get(sb, binding.resource, &id.to_ascii_lowercase())
            .map(|r| r.body);
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            (CLUSTER, CrudVerb::Upsert | CrudVerb::Update) => {
                if let Some(body) = self.shape(ctx, &id, previous.as_ref())? {
                    out.body = Body::Json(body);
                }
                self.start_cluster(ctx, &id);
            }
            (CLUSTER, CrudVerb::Delete) => {
                self.stop_cluster(ctx, &id);
                delete_descendants(engine, sb, &id);
            }
            _ => {}
        }
        if binding.resource == CLUSTER {
            if let Body::Json(body) = &mut out.body {
                self.observe(ctx, body);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let c = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.ContainerService/managedClusters/k";
        assert_eq!(
            pool_path(&format!("{c}/agentPools/np")),
            (c.to_string(), Some("np".into()))
        );
        assert_eq!(pool_path(&format!("{c}/agentPools")), (c.to_string(), None));
        let kc = kubeconfig(c, "k-1.hcp.eastus.azmk8s.io", "clusterUser");
        let yaml = base64::engine::general_purpose::STANDARD
            .decode(kc["kubeconfigs"][0]["value"].as_str().unwrap())
            .unwrap();
        let yaml = String::from_utf8(yaml).unwrap();
        assert!(yaml.contains("server: https://k-1.hcp.eastus.azmk8s.io:443"));
        assert!(yaml.contains("name: clusterUser_rg_k"));
    }
}
