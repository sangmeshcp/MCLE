#![forbid(unsafe_code)]
//! Amazon EMR: clusters, steps, instance groups and fleets, security configurations and tags.
//! A cluster is a record with no machines behind it. With `--sidecars` its spark-submit steps
//! run, each in a container of the plain Apache Spark image.

#[path = "../gen/mod.rs"]
pub mod gen;

mod capacity;
mod steps;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

const PAGE: usize = 50;
const MAX_STEPS: usize = 256;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Service(Arc::new(Emr {
        host: host.clone(),
        clusters: Store::new(host.state.clone(), "emr-clusters"),
        security: Store::new(host.state.clone(), "emr-security"),
        block: Store::new(host.state.clone(), "emr-block-public-access"),
        lock: Mutex::new(()),
    })))
}

/// An account and region of one sandbox.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    pub sb: SandboxId,
    pub account: String,
    pub region: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Place {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        Place {
            sb: ctx.sandbox.clone(),
            account,
            region,
        }
    }

    pub fn key(&self, name: &str) -> String {
        format!("{}/{}/{name}", self.account, self.region)
    }

    pub fn arn(&self, resource: &str) -> String {
        format!(
            "arn:aws:elasticmapreduce:{}:{}:{resource}",
            self.region, self.account
        )
    }
}

/// Clusters are keyed `{account}/{region}/{id}` and hold their steps, groups and fleets.
pub(crate) struct Emr {
    pub host: Host,
    pub clusters: Store<Value>,
    security: Store<Value>,
    block: Store<Value>,
    lock: Mutex<()>,
}

struct Service(Arc<Emr>);

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidRequestException")
}

pub(crate) fn refused(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub(crate) fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// A page of `items` from the position `Marker` names.
pub(crate) fn page(body: &Value, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let start = match body["Marker"].as_str() {
        None | Some("") => 0,
        Some(m) => m
            .parse::<usize>()
            .map_err(|_| invalid("Marker is not valid."))?,
    };
    let end = items.len().min(start.saturating_add(PAGE));
    let mut out = json!({ member: items.get(start..end).unwrap_or_default() });
    if end < items.len() {
        out["Marker"] = json!(end.to_string());
    }
    Ok(out)
}

pub(crate) fn terminated(cluster: &Value) -> bool {
    text(&cluster["Status"]["State"]).starts_with("TERMINAT")
}

fn add_tags(old: &Value, given: &Value) -> Result<Value, CloudError> {
    let mut tags: Map<String, Value> = list(old)
        .iter()
        .map(|t| (text(&t["Key"]).to_string(), t["Value"].clone()))
        .collect();
    for t in list(given) {
        let k = text(&t["Key"]);
        if k.is_empty() || k.len() > 128 || k.starts_with("aws:") || text(&t["Value"]).len() > 256 {
            return Err(invalid(format!("Invalid tag key or value: {k}")));
        }
        tags.insert(k.into(), json!(text(&t["Value"])));
    }
    if tags.len() > 50 {
        return Err(invalid("A cluster can have at most 50 tags."));
    }
    Ok(json!(tags
        .into_iter()
        .map(|(k, v)| json!({"Key": k, "Value": v}))
        .collect::<Vec<_>>()))
}

/// A role given by name or ARN, as an ARN. An instance profile is taken to have a role of its
/// own name, as the console makes them.
pub(crate) fn role_arn(account: &str, role: &str) -> String {
    if role.starts_with("arn:") && role.contains(":role/") {
        return role.to_string();
    }
    let name = role.rsplit('/').next().unwrap_or(role);
    format!("arn:aws:iam::{account}:role/{name}")
}

impl Emr {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    pub(crate) fn id(&self, prefix: &str) -> String {
        let tail = self
            .host
            .ids
            .pick_alphabet(13, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
        format!("{prefix}-{tail}")
    }

    pub(crate) fn cluster(&self, place: &Place, id: &str) -> Result<Value, CloudError> {
        self.clusters
            .get(&place.sb, &place.key(id))
            .ok_or_else(|| invalid(format!("Cluster id '{id}' is not valid.")))
    }

    pub(crate) fn save(&self, place: &Place, cluster: &Value) -> Result<(), CloudError> {
        let id = text(&cluster["Id"]);
        self.clusters.put(&place.sb, &place.key(id), cluster)?;
        Ok(())
    }

    pub(crate) fn all(&self, place: &Place) -> Vec<Value> {
        self.clusters
            .list(&place.sb, &place.key(""))
            .into_iter()
            .map(|(_, c)| c)
            .collect()
    }

    pub(crate) fn terminate(&self, cluster: &mut Value, code: &str, message: &str, errors: bool) {
        let state = if errors {
            "TERMINATED_WITH_ERRORS"
        } else {
            "TERMINATED"
        };
        cluster["Status"]["State"] = json!(state);
        cluster["Status"]["StateChangeReason"] = json!({"Code": code, "Message": message});
        cluster["Status"]["Timeline"]["EndDateTime"] = json!(self.now());
    }

    async fn run_job_flow(&self, ctx: &RequestContext, body: &Value) -> Result<Value, CloudError> {
        let place = Place::of(ctx);
        let name = text(&body["Name"]);
        if name.is_empty() || name.len() > 256 {
            return Err(refused("Name must be 1 to 256 characters."));
        }
        let instances = &body["Instances"];
        if !instances.is_object() {
            return Err(refused("Instances is required."));
        }
        let release = text(&body["ReleaseLabel"]);
        if !release.is_empty() && !release.starts_with("emr-") {
            return Err(refused(format!(
                "The release label {release} is not valid."
            )));
        }
        let sidecars = steps::available(&self.host);
        if sidecars {
            if !list(&body["BootstrapActions"]).is_empty() {
                return Err(refused(
                    "MCLE cannot run bootstrap actions; without --sidecars they are recorded.",
                ));
            }
            steps::check_configurations(&body["Configurations"])?;
        }
        let security = text(&body["SecurityConfiguration"]);
        if !security.is_empty() && self.security.get(&place.sb, &place.key(security)).is_none() {
            return Err(invalid(format!(
                "Security configuration with name '{security}' does not exist."
            )));
        }
        for (key, service) in [
            ("ServiceRole", "elasticmapreduce.amazonaws.com"),
            ("StepExecutionRoleArn", "elasticmapreduce.amazonaws.com"),
            ("JobFlowRole", "ec2.amazonaws.com"),
        ] {
            let role = text(&body[key]);
            if !role.is_empty() {
                let arn = role_arn(&place.account, role);
                mcle_cloud_aws::targets::pass_role(&self.host, ctx, &arn, service).await?;
            }
        }
        let level = match &body["StepConcurrencyLevel"] {
            Value::Null => 1,
            v => steps::concurrency(v)?,
        };
        let idle = match &body["AutoTerminationPolicy"] {
            Value::Null => None,
            policy => Some(idle_timeout(policy)?),
        };
        let id = self.id("j");
        let (groups, fleets) = capacity::initial(self, instances)?;
        let mut new_steps = Vec::new();
        for config in list(&body["Steps"]) {
            new_steps.push(self.new_step(config, text(&body["StepExecutionRoleArn"]))?);
        }
        if new_steps.len() > MAX_STEPS {
            return Err(refused(format!(
                "A request takes at most {MAX_STEPS} steps."
            )));
        }
        let now = self.now();
        let keep = instances["KeepJobFlowAliveWhenNoSteps"] == true;
        let mut cluster = json!({
            "Id": id, "Name": name,
            "ClusterArn": place.arn(&format!("cluster/{id}")),
            "Status": {"State": "WAITING", "StateChangeReason": {},
                       "Timeline": {"CreationDateTime": now, "ReadyDateTime": now}},
            "InstanceCollectionType":
                if fleets.is_empty() { "INSTANCE_GROUP" } else { "INSTANCE_FLEET" },
            "AutoTerminate": !keep,
            "TerminationProtected": instances["TerminationProtected"] == true,
            "UnhealthyNodeReplacement": instances["UnhealthyNodeReplacement"] == true,
            "VisibleToAllUsers": body["VisibleToAllUsers"] != false,
            "Applications": list(&body["Applications"]),
            "Configurations": list(&body["Configurations"]),
            "NormalizedInstanceHours": 0,
            "StepConcurrencyLevel": level,
            "Tags": add_tags(&Value::Null, &body["Tags"])?,
            "Ec2InstanceAttributes": capacity::ec2_attributes(body),
            "_groups": groups, "_fleets": fleets, "_steps": new_steps,
            "_bootstrap": list(&body["BootstrapActions"]),
            "_idleSince": now,
        });
        for key in [
            "LogUri",
            "LogEncryptionKmsKeyId",
            "ReleaseLabel",
            "ServiceRole",
            "AutoScalingRole",
            "SecurityConfiguration",
            "ScaleDownBehavior",
            "CustomAmiId",
            "EbsRootVolumeSize",
            "EbsRootVolumeIops",
            "EbsRootVolumeThroughput",
            "RepoUpgradeOnBoot",
            "KerberosAttributes",
            "OSReleaseLabel",
            "PlacementGroups",
            "MonitoringConfiguration",
        ] {
            if !body[key].is_null() {
                cluster[key] = body[key].clone();
            }
        }
        if let Some(v) = body["AmiVersion"].as_str() {
            cluster["RequestedAmiVersion"] = json!(v);
        }
        if let Some(policy) = body.get("ManagedScalingPolicy").filter(|p| !p.is_null()) {
            cluster["_managedScaling"] = policy.clone();
        }
        if let Some(seconds) = idle {
            cluster["_idleTimeout"] = json!(seconds);
        }
        if let Some(role) = body["JobFlowRole"].as_str() {
            cluster["_jobFlowRole"] = json!(role);
        }
        {
            let _guard = self.lock();
            self.save(&place, &cluster)?;
        }
        Ok(json!({"JobFlowId": id, "ClusterArn": cluster["ClusterArn"]}))
    }

    /// A cluster as `DescribeCluster` answers it: without what MCLE keeps for itself.
    fn public(cluster: &Value) -> Value {
        let mut out = cluster.clone();
        if let Some(o) = out.as_object_mut() {
            o.retain(|k, _| !k.starts_with('_'));
        }
        out
    }

    fn list_clusters(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let states = list(&body["ClusterStates"]);
        let created = |c: &Value| c["Status"]["Timeline"]["CreationDateTime"].as_f64();
        let mut all: Vec<Value> = self
            .all(place)
            .into_iter()
            .filter(|c| states.is_empty() || states.contains(&c["Status"]["State"]))
            .filter(|c| {
                let at = created(c).unwrap_or_default();
                body["CreatedAfter"].as_f64().is_none_or(|t| at >= t)
                    && body["CreatedBefore"].as_f64().is_none_or(|t| at <= t)
            })
            .collect();
        all.sort_by(|a, b| {
            created(b)
                .unwrap_or_default()
                .total_cmp(&created(a).unwrap_or_default())
        });
        let summaries = all
            .iter()
            .map(|c| {
                json!({"Id": c["Id"], "Name": c["Name"], "Status": c["Status"],
                       "NormalizedInstanceHours": 0, "ClusterArn": c["ClusterArn"]})
            })
            .collect();
        page(body, "Clusters", summaries)
    }

    /// The clusters `JobFlowIds` names, all of which must exist.
    fn job_flows(&self, place: &Place, body: &Value) -> Result<Vec<Value>, CloudError> {
        let ids = list(&body["JobFlowIds"]);
        if ids.is_empty() {
            return Err(refused("JobFlowIds is required."));
        }
        ids.iter().map(|id| self.cluster(place, text(id))).collect()
    }

    fn terminate_job_flows(&self, place: &Place, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let clusters = self.job_flows(place, body)?;
        if clusters
            .iter()
            .any(|c| !terminated(c) && c["TerminationProtected"] == true)
        {
            return Err(refused(
                "Could not shut down one or more job flows since they are termination protected.",
            ));
        }
        for mut cluster in clusters {
            if terminated(&cluster) {
                continue;
            }
            self.stop_all(place, &mut cluster);
            self.terminate(
                &mut cluster,
                "USER_REQUEST",
                "Terminated by user request",
                false,
            );
            self.save(place, &cluster)?;
        }
        Ok(json!({}))
    }

    /// Sets a flag of each cluster `JobFlowIds` names.
    fn flag(&self, place: &Place, body: &Value, from: &str, to: &str) -> Result<Value, CloudError> {
        let value = body[from]
            .as_bool()
            .ok_or_else(|| refused(format!("{from} is required.")))?;
        let _guard = self.lock();
        for mut cluster in self.job_flows(place, body)? {
            if terminated(&cluster) {
                return Err(refused("A terminated cluster cannot be changed."));
            }
            cluster[to] = match to {
                "AutoTerminate" => json!(!value),
                _ => json!(value),
            };
            self.save(place, &cluster)?;
        }
        Ok(json!({}))
    }

    /// The cluster `member` names, which must still be running.
    pub(crate) fn live(&self, place: &Place, id: &str) -> Result<Value, CloudError> {
        let cluster = self.cluster(place, id)?;
        if terminated(&cluster) {
            return Err(invalid(format!("Cluster {id} is terminated.")));
        }
        Ok(cluster)
    }

    fn tag(&self, place: &Place, body: &Value, add: bool) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.live(place, text(&body["ResourceId"]))?;
        cluster["Tags"] = if add {
            add_tags(&cluster["Tags"], &body["Tags"])?
        } else {
            let keys = list(&body["TagKeys"]);
            json!(list(&cluster["Tags"])
                .iter()
                .filter(|t| !keys.contains(&t["Key"]))
                .collect::<Vec<_>>())
        };
        self.save(place, &cluster)?;
        Ok(json!({}))
    }

    fn security(&self, place: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let name = text(&body["Name"]);
        let found = self.security.get(&place.sb, &place.key(name));
        let missing = || {
            invalid(format!(
                "Security configuration with name '{name}' does not exist."
            ))
        };
        match op {
            "CreateSecurityConfiguration" => {
                if name.is_empty() || name.len() > 10280 {
                    return Err(invalid("Name is required."));
                }
                if found.is_some() {
                    return Err(invalid(format!(
                        "Security configuration with name '{name}' already exists."
                    )));
                }
                let document = text(&body["SecurityConfiguration"]);
                if !serde_json::from_str::<Value>(document).is_ok_and(|d| d.is_object()) {
                    return Err(invalid("SecurityConfiguration must be a JSON object."));
                }
                let now = self.now();
                let record = json!({"Name": name, "SecurityConfiguration": document,
                                    "CreationDateTime": now});
                self.security.put(&place.sb, &place.key(name), &record)?;
                Ok(json!({"Name": name, "CreationDateTime": now}))
            }
            "DescribeSecurityConfiguration" => found.ok_or_else(missing),
            "DeleteSecurityConfiguration" => {
                found.ok_or_else(missing)?;
                self.security.delete(&place.sb, &place.key(name));
                Ok(json!({}))
            }
            _ => {
                let all = self
                    .security
                    .list(&place.sb, &place.key(""))
                    .into_iter()
                    .map(|(_, c)| {
                        json!({"Name": c["Name"], "CreationDateTime": c["CreationDateTime"]})
                    })
                    .collect();
                page(body, "SecurityConfigurations", all)
            }
        }
    }

    /// `Put`, `Get` and `Remove` of one policy a cluster holds under `key`.
    fn policy(
        &self,
        place: &Place,
        body: &Value,
        verb: &str,
        key: &str,
        member: &str,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let mut cluster = self.cluster(place, text(&body["ClusterId"]))?;
        match verb {
            "Get" => Ok(match key {
                "_idleTimeout" => match cluster[key].as_u64() {
                    Some(s) => json!({member: {"IdleTimeout": s}}),
                    None => json!({}),
                },
                _ if cluster[key].is_null() => json!({}),
                _ => json!({member: cluster[key]}),
            }),
            "Put" => {
                if terminated(&cluster) {
                    return Err(invalid("A terminated cluster cannot be changed."));
                }
                let policy = &body[member];
                cluster[key] = match key {
                    "_idleTimeout" => {
                        cluster["_idleSince"] = json!(self.now());
                        json!(idle_timeout(policy)?)
                    }
                    _ if policy["ComputeLimits"].is_object() => policy.clone(),
                    _ => return Err(refused(format!("{member} is not valid."))),
                };
                self.save(place, &cluster)?;
                Ok(json!({}))
            }
            _ => {
                if let Some(o) = cluster.as_object_mut() {
                    o.remove(key);
                }
                self.save(place, &cluster)?;
                Ok(json!({}))
            }
        }
    }

    fn block_public_access(
        &self,
        place: &Place,
        op: &str,
        body: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock();
        let key = place.key("configuration");
        if op == "PutBlockPublicAccessConfiguration" {
            let config = &body["BlockPublicAccessConfiguration"];
            if !config["BlockPublicSecurityGroupRules"].is_boolean() {
                return Err(invalid("BlockPublicSecurityGroupRules is required."));
            }
            let record = json!({"config": config, "at": self.now()});
            self.block.put(&place.sb, &key, &record)?;
            return Ok(json!({}));
        }
        let record = self.block.get(&place.sb, &key).unwrap_or_else(|| {
            json!({"config": {"BlockPublicSecurityGroupRules": true,
                    "PermittedPublicSecurityGroupRuleRanges": [{"MinRange": 22, "MaxRange": 22}]},
                   "at": 0})
        });
        Ok(json!({
            "BlockPublicAccessConfiguration": record["config"],
            "BlockPublicAccessConfigurationMetadata": {
                "CreationDateTime": record["at"],
                "CreatedByArn": format!("arn:aws:iam::{}:root", place.account),
            },
        }))
    }
}

fn idle_timeout(policy: &Value) -> Result<u64, CloudError> {
    policy["IdleTimeout"]
        .as_u64()
        .filter(|s| (60..=604_800).contains(s))
        .ok_or_else(|| refused("IdleTimeout must be between 60 and 604800 seconds."))
}

#[async_trait::async_trait]
impl ServiceFacade for Service {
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
        let s = &self.0;
        let place = Place::of(ctx);
        let b = &input.body;
        // What finished or timed out since the last call is recorded first.
        s.refresh(&place);
        let out = match meta.name {
            "RunJobFlow" => s.run_job_flow(ctx, b).await,
            "DescribeCluster" => {
                let cluster = s.cluster(&place, text(&b["ClusterId"]))?;
                Ok(json!({ "Cluster": Emr::public(&cluster) }))
            }
            "ListClusters" => s.list_clusters(&place, b),
            "TerminateJobFlows" => s.terminate_job_flows(&place, b),
            "SetTerminationProtection" => {
                s.flag(&place, b, "TerminationProtected", "TerminationProtected")
            }
            "SetVisibleToAllUsers" => s.flag(&place, b, "VisibleToAllUsers", "VisibleToAllUsers"),
            "SetKeepJobFlowAliveWhenNoSteps" => {
                s.flag(&place, b, "KeepJobFlowAliveWhenNoSteps", "AutoTerminate")
            }
            "SetUnhealthyNodeReplacement" => s.flag(
                &place,
                b,
                "UnhealthyNodeReplacement",
                "UnhealthyNodeReplacement",
            ),
            "ModifyCluster" => s.modify_cluster(&place, b),
            "AddJobFlowSteps" => s.add_steps(ctx, b).await,
            "ListSteps" => s.list_steps(&place, b),
            "DescribeStep" => s.describe_step(&place, b),
            "CancelSteps" => s.cancel_steps(&place, b),
            "ListInstanceGroups" => s.list_groups(&place, b),
            "AddInstanceGroups" => s.add_groups(&place, b),
            "ModifyInstanceGroups" => s.modify_groups(&place, b),
            "ListInstanceFleets" => s.list_fleets(&place, b),
            "AddInstanceFleet" => s.add_fleet(&place, b),
            "ModifyInstanceFleet" => s.modify_fleet(&place, b),
            "ListBootstrapActions" => {
                let cluster = s.cluster(&place, text(&b["ClusterId"]))?;
                let actions = list(&cluster["_bootstrap"])
                    .iter()
                    .map(|a| {
                        let script = &a["ScriptBootstrapAction"];
                        json!({"Name": a["Name"], "ScriptPath": script["Path"],
                               "Args": list(&script["Args"])})
                    })
                    .collect();
                page(b, "BootstrapActions", actions)
            }
            "AddTags" => s.tag(&place, b, true),
            "RemoveTags" => s.tag(&place, b, false),
            "CreateSecurityConfiguration"
            | "DescribeSecurityConfiguration"
            | "ListSecurityConfigurations"
            | "DeleteSecurityConfiguration" => s.security(&place, meta.name, b),
            "PutManagedScalingPolicy"
            | "GetManagedScalingPolicy"
            | "RemoveManagedScalingPolicy" => {
                let verb = meta.name.split("Managed").next().unwrap_or_default();
                s.policy(&place, b, verb, "_managedScaling", "ManagedScalingPolicy")
            }
            "PutAutoTerminationPolicy"
            | "GetAutoTerminationPolicy"
            | "RemoveAutoTerminationPolicy" => {
                let verb = meta.name.split("Auto").next().unwrap_or_default();
                s.policy(&place, b, verb, "_idleTimeout", "AutoTerminationPolicy")
            }
            "PutBlockPublicAccessConfiguration" | "GetBlockPublicAccessConfiguration" => {
                s.block_public_access(&place, meta.name, b)
            }
            name => Err(CloudError::not_implemented("emr", name)),
        }?;
        // A new step, a cancelled one or a changed concurrency level may let steps start.
        s.advance_all(&place).await;
        Ok(OpOutput::json(out))
    }
}
