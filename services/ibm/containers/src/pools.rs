//! Worker pools and their workers. A pool is a record of its cluster; its workers follow from
//! its zones and size, so a resize or a zone change is visible at once.

use crate::{key, missing, valid_name, Containers};
use mcle_cloud_ibm::records::{self, conflict, Kind};
use mcle_engine_compute::cluster::ClusterPhase;
use mcle_engine_compute::{Compute, ComputeEngine};
use mcle_sdk::{CloudError, OpInput, RequestContext};
use serde_json::{json, Map, Value};

pub(crate) static POOL: Kind = Kind::new("containers.worker_pool", "Worker pool");
/// Records of the VPC service, which a pool's zones refer to.
static SUBNET: Kind = Kind::new("vpc.subnet", "Subnet");

/// MCLE's own bound, so that a size cannot make a listing of any length.
const MAX_PER_ZONE: u64 = 500;
const OPERATING_SYSTEM: &str = "UBUNTU_24_64";
const DEFAULT_POOL: &str = "default";

fn pool_not_found() -> CloudError {
    missing("The specified worker pool could not be found.")
}

fn text<'a>(v: &'a Value, field: &str) -> &'a str {
    v[field].as_str().unwrap_or_default()
}

fn zones(pool: &Value) -> &[Value] {
    pool["zones"].as_array().map_or(&[], Vec::as_slice)
}

pub(crate) fn size(pool: &Value) -> u64 {
    pool["workerCount"].as_u64().unwrap_or(0)
}

/// `bx2.4x16`, or with a storage suffix, `bx2d.4x16.300gb`.
fn valid_flavor(f: &str) -> bool {
    let mut parts = f.split('.');
    let family = parts.next().unwrap_or_default();
    let shape = parts.next().and_then(|s| s.split_once('x'));
    !family.is_empty()
        && shape.is_some_and(|(c, m)| c.parse::<u32>().is_ok() && m.parse::<u32>().is_ok())
}

fn count(v: &Value) -> Result<u64, CloudError> {
    v.as_u64().filter(|n| *n <= MAX_PER_ZONE).ok_or_else(|| {
        records::invalid(format!(
            "The number of workers per zone must be from 0 to {MAX_PER_ZONE}."
        ))
    })
}

fn labels(v: &Value) -> Result<Value, CloudError> {
    match v {
        Value::Null => Ok(json!({})),
        Value::Object(m) if m.values().all(Value::is_string) => Ok(v.clone()),
        _ => Err(records::invalid("labels must map strings to strings")),
    }
}

fn taints(v: &Value) -> Result<Value, CloudError> {
    let map = match v {
        Value::Null => return Ok(json!({})),
        Value::Object(m) => m,
        _ => return Err(records::invalid("taints must map keys to value:effect")),
    };
    for t in map.values() {
        let effect = t.as_str().and_then(|t| t.rsplit_once(':')).map(|(_, e)| e);
        if !matches!(
            effect,
            Some("NoSchedule" | "PreferNoSchedule" | "NoExecute")
        ) {
            return Err(records::invalid(
                "A taint is value:effect with the effect NoSchedule, PreferNoSchedule or NoExecute.",
            ));
        }
    }
    Ok(v.clone())
}

impl Containers {
    pub(crate) fn pools(&self, ctx: &RequestContext, cluster: &str) -> Vec<Value> {
        let mut pools = self.records.children(ctx, &POOL, "clusterID", cluster);
        pools.sort_by(|a, b| {
            (
                text(a, "poolName") != DEFAULT_POOL,
                text(a, "createdDate"),
                text(a, "poolName"),
            )
                .cmp(&(
                    text(b, "poolName") != DEFAULT_POOL,
                    text(b, "createdDate"),
                    text(b, "poolName"),
                ))
        });
        pools
    }

    /// The pool of `cluster` that an id or a name stands for.
    fn pool(&self, ctx: &RequestContext, cluster: &str, named: &str) -> Result<Value, CloudError> {
        self.pools(ctx, cluster)
            .into_iter()
            .find(|p| p["id"] == named || p["poolName"] == named)
            .ok_or_else(pool_not_found)
    }

    /// `(cluster id, pool)` a request names in `cluster` and `workerpool`.
    fn named_pool(
        &self,
        ctx: &RequestContext,
        cluster: &str,
        pool: &str,
    ) -> Result<(Value, Value), CloudError> {
        let c = self.cluster(ctx, cluster)?;
        let p = self.pool(ctx, text(&c, "id"), pool)?;
        Ok((c, p))
    }

    /// A zone of a request, checked against the subnet it names.
    fn zone(&self, ctx: &RequestContext, vpc: &str, z: &Value) -> Result<Value, CloudError> {
        let (id, subnet) = (text(z, "id"), text(z, "subnetID"));
        if id.is_empty() || subnet.is_empty() {
            return Err(records::invalid("A zone needs an id and a subnetID."));
        }
        let found = self
            .records
            .find(ctx, &SUBNET, subnet)
            .filter(|s| s["vpc"]["id"] == vpc)
            .ok_or_else(|| {
                records::invalid(format!("The subnet {subnet} is not in the VPC {vpc}."))
            })?;
        if found["zone"]["name"] != id {
            return Err(records::invalid(format!(
                "The subnet {subnet} is not in the zone {id}."
            )));
        }
        Ok(json!({"id": id, "subnetID": subnet}))
    }

    /// A new pool from the fields of a create request. `b` holds the pool's settings.
    pub(crate) fn new_pool(
        &self,
        ctx: &RequestContext,
        cluster: &str,
        name: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if !valid_name(name) {
            return Err(records::invalid(
                "The worker pool name must start with a letter and have at most 32 letters, \
                 digits, `-` or `_`.",
            ));
        }
        let vpc = text(b, "vpcID");
        if vpc.is_empty() {
            return Err(records::invalid("vpcID is required."));
        }
        let flavor = text(b, "flavor");
        if !valid_flavor(flavor) {
            return Err(records::invalid(format!(
                "Unknown worker flavor `{flavor}`."
            )));
        }
        let requested = b["zones"].as_array().map_or(&[][..], Vec::as_slice);
        let mut list: Vec<Value> = Vec::new();
        for z in requested {
            let z = self.zone(ctx, vpc, z)?;
            if list.iter().any(|have| have["id"] == z["id"]) {
                return Err(records::invalid("A zone is listed twice."));
            }
            list.push(z);
        }
        let id = format!("{cluster}-{}", &self.records.uuid().replace('-', "")[..7]);
        let operating_system = Some(text(b, "operatingSystem"))
            .filter(|s| !s.is_empty())
            .unwrap_or(OPERATING_SYSTEM);
        let mut pool = json!({
            "id": id,
            "clusterID": cluster,
            "poolName": name,
            "flavor": flavor,
            "workerCount": count(&b["workerCount"])?,
            "vpcID": vpc,
            "zones": list,
            "labels": labels(&b["labels"])?,
            "taints": {},
            "operatingSystem": operating_system,
            "createdDate": self.records.now(),
        });
        if let Some(kms) = b["workerVolumeEncryption"].as_object() {
            pool["workerVolumeEncryption"] = Value::Object(kms.clone());
        }
        if let Some(disk) = b["secondaryStorageOption"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            pool["secondaryStorageOption"] = json!({"name": disk});
        }
        Ok(pool)
    }

    pub(crate) fn store_pool(&self, ctx: &RequestContext, pool: &Value) -> Result<(), CloudError> {
        let key = format!("{}/{}", text(pool, "clusterID"), text(pool, "id"));
        self.records.put(ctx, &POOL, &key, pool)
    }

    fn drop_pool(&self, ctx: &RequestContext, cluster: &str, pool: &str) -> Result<(), CloudError> {
        self.records
            .delete(ctx, &POOL, &format!("{cluster}/{pool}"))
            .map(|_| ())
    }

    pub(crate) fn drop_pools(&self, ctx: &RequestContext, cluster: &str) {
        for p in self.pools(ctx, cluster) {
            let _ = self.drop_pool(ctx, cluster, text(&p, "id"));
        }
    }

    fn change_pool(
        &self,
        ctx: &RequestContext,
        pool: &Value,
        change: impl FnOnce(&mut Value) -> Result<(), CloudError>,
    ) -> Result<(), CloudError> {
        let key = format!("{}/{}", text(pool, "clusterID"), text(pool, "id"));
        self.records.modify(ctx, &POOL, &key, change).map(|_| ())
    }

    pub(crate) fn create_worker_pool(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let cluster = self.cluster(ctx, text(b, "cluster"))?;
        let cid = text(&cluster, "id").to_string();
        let name = text(b, "name");
        if self.pool(ctx, &cid, name).is_ok() {
            return Err(conflict(format!(
                "A worker pool named {name} already exists."
            )));
        }
        // IBM's Go client sends the encryption settings flat, the Terraform provider nested.
        let mut b = b.clone();
        if let Some(kms) = b["kmsInstanceID"].as_str().map(str::to_string) {
            b["workerVolumeEncryption"] =
                json!({"kmsInstanceID": kms, "workerVolumeCRKID": b["workerVolumeCRKID"]});
        }
        let pool = self.new_pool(ctx, &cid, name, &b)?;
        self.store_pool(ctx, &pool)?;
        Ok(json!({"workerPoolID": pool["id"]}))
    }

    /// A pool as the v2 API reports it.
    fn pool_view(pool: &Value) -> Value {
        let mut v = pool.clone();
        let n = size(pool);
        v["zones"] = zones(pool)
            .iter()
            .map(|z| {
                json!({"id": z["id"], "workerCount": n,
                    "subnets": [{"id": z["subnetID"], "primary": true}]})
            })
            .collect();
        v["provider"] = json!("vpc-gen2");
        v["isolation"] = json!("public");
        v["autoscaleEnabled"] = json!(false);
        v["lifecycle"] = json!({"actualState": "deployed", "desiredState": "deployed"});
        if let Some(o) = v.as_object_mut() {
            o.remove("clusterID");
        }
        v
    }

    pub(crate) fn get_worker_pool(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let (_, pool) = self.named_pool(
            ctx,
            input.query("cluster").unwrap_or_default(),
            input.query("workerpool").unwrap_or_default(),
        )?;
        Ok(Self::pool_view(&pool))
    }

    pub(crate) fn list_worker_pools(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let cluster = self.cluster(ctx, input.query("cluster").unwrap_or_default())?;
        let pools = self.pools(ctx, text(&cluster, "id"));
        Ok(pools.iter().map(Self::pool_view).collect())
    }

    fn resize(&self, ctx: &RequestContext, pool: &Value, n: &Value) -> Result<(), CloudError> {
        let n = count(n)?;
        self.change_pool(ctx, pool, |p| {
            p["workerCount"] = json!(n);
            Ok(())
        })
    }

    /// `resizeWorkerPool`, `setWorkerPoolLabels`, `setWorkerPoolTaints` and
    /// `setWorkerPoolOperatingSystem`, which name the pool in the body.
    pub(crate) fn set_on_pool(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let b = &input.body;
        let pool = Some(text(b, "workerpool"))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| text(b, "workerPool"));
        let (_, pool) = self.named_pool(ctx, text(b, "cluster"), pool)?;
        match op {
            "resize_worker_pool" => self.resize(ctx, &pool, &b["size"]),
            "set_worker_pool_labels" => {
                let value = labels(&b["labels"])?;
                self.change_pool(ctx, &pool, |p| {
                    p["labels"] = value;
                    Ok(())
                })
            }
            "set_worker_pool_taints" => {
                let value = taints(&b["taints"])?;
                self.change_pool(ctx, &pool, |p| {
                    p["taints"] = value;
                    Ok(())
                })
            }
            _ => {
                let os = text(b, "operatingSystem");
                if os.is_empty() {
                    return Err(records::invalid("operatingSystem is required."));
                }
                self.change_pool(ctx, &pool, |p| {
                    p["operatingSystem"] = json!(os);
                    Ok(())
                })
            }
        }
    }

    /// `PATCH /v1/clusters/{c}/workerpools/{p}`, the classic form of a resize or relabel.
    pub(crate) fn patch_worker_pool(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let (_, pool) = self.named_pool(
            ctx,
            input.param("idOrName").unwrap_or_default(),
            input.param("poolidOrName").unwrap_or_default(),
        )?;
        let b = &input.body;
        match text(b, "state") {
            "resizing" => self.resize(ctx, &pool, &b["sizePerZone"]),
            "labels" => {
                let value = labels(&b["labels"])?;
                self.change_pool(ctx, &pool, |p| {
                    p["labels"] = value;
                    Ok(())
                })
            }
            other => Err(records::invalid(format!(
                "A worker pool is changed with the state `resizing` or `labels`, not `{other}`."
            ))),
        }
    }

    pub(crate) fn delete_worker_pool(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let (cluster, pool) = self.named_pool(
            ctx,
            input.param("idOrName").unwrap_or_default(),
            input.param("poolidOrName").unwrap_or_default(),
        )?;
        let cid = text(&cluster, "id");
        if self.pools(ctx, cid).len() == 1 {
            return Err(conflict("A cluster needs at least one worker pool."));
        }
        self.drop_pool(ctx, cid, text(&pool, "id"))
    }

    pub(crate) fn add_zone(&self, ctx: &RequestContext, input: &OpInput) -> Result<(), CloudError> {
        let b = &input.body;
        // The Go client sends `workerpool`, the Terraform provider `workerPoolID`.
        let named = Some(text(b, "workerpool"))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| text(b, "workerPoolID"));
        let (_, pool) = self.named_pool(ctx, text(b, "cluster"), named)?;
        let zone = self.zone(ctx, text(&pool, "vpcID"), b)?;
        self.change_pool(ctx, &pool, |p| {
            let list = p["zones"]
                .as_array_mut()
                .ok_or_else(|| CloudError::internal("pool without zones"))?;
            if list.iter().any(|z| z["id"] == zone["id"]) {
                return Err(conflict("The worker pool already has that zone."));
            }
            list.push(zone);
            Ok(())
        })
    }

    pub(crate) fn remove_zone(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<(), CloudError> {
        let (_, pool) = self.named_pool(
            ctx,
            input.param("idOrName").unwrap_or_default(),
            input.param("poolidOrName").unwrap_or_default(),
        )?;
        let zone = input.param("zoneid").unwrap_or_default();
        self.change_pool(ctx, &pool, |p| {
            let list = p["zones"]
                .as_array_mut()
                .ok_or_else(|| CloudError::internal("pool without zones"))?;
            if !list.iter().any(|z| z["id"] == zone) {
                return Err(mcle_cloud_ibm::access::not_found("Zone", zone));
            }
            list.retain(|z| z["id"] != zone);
            Ok(())
        })
    }

    /// The workers of a cluster, or of one of its pools.
    fn workers(&self, ctx: &RequestContext, cluster: &Value, pool: &str) -> Vec<Value> {
        let cid = text(cluster, "id");
        let phase = Compute::of(&self.host)
            .cluster_status(&ctx.sandbox, &key(cid))
            .map(|s| s.phase);
        let (actual, health, message) = match phase {
            Some(ClusterPhase::Creating) => ("provisioning", "provisioning", "Deploying"),
            Some(ClusterPhase::Failed(_)) => ("provision_failed", "critical", "Failed"),
            _ => ("deployed", "normal", "Ready"),
        };
        let version = text(cluster, "masterKubeVersion");
        let mut out = Vec::new();
        for p in self.pools(ctx, cid) {
            if !pool.is_empty() && p["id"] != pool && p["poolName"] != pool {
                continue;
            }
            let suffix = text(&p, "id").rsplit('-').next().unwrap_or_default();
            let mut labels = Map::new();
            labels.extend(p["labels"].as_object().cloned().unwrap_or_default());
            for z in zones(&p) {
                for n in 0..size(&p) {
                    out.push(json!({
                        "id": format!("kube-{cid}-{suffix}-{}-{n:08}", text(z, "id")),
                        "flavor": p["flavor"],
                        "poolID": p["id"],
                        "poolName": p["poolName"],
                        "location": z["id"],
                        "kubeVersion": {"actual": version, "desired": version, "target": version},
                        "lifecycle": {"actualState": actual, "desiredState": "deployed",
                            "actualOperatingSystem": p["operatingSystem"]},
                        "health": {"state": health, "message": message},
                        "networkInterfaces": [{"subnetID": z["subnetID"], "primary": true}],
                    }));
                }
            }
        }
        out
    }

    pub(crate) fn list_workers(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let cluster = self.cluster(ctx, input.query("cluster").unwrap_or_default())?;
        let pool = input.query("pool").unwrap_or_default();
        Ok(self.workers(ctx, &cluster, pool).into())
    }

    pub(crate) fn get_worker(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let cluster = self.cluster(ctx, input.query("cluster").unwrap_or_default())?;
        let id = input.query("worker").unwrap_or_default();
        self.workers(ctx, &cluster, "")
            .into_iter()
            .find(|w| w["id"] == id)
            .ok_or_else(|| mcle_cloud_ibm::access::not_found("Worker", id))
    }
}
