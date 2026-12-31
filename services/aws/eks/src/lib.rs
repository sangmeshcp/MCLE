#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod kubernetes;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const CLUSTER: &str = "eks-cluster";
const ADDON: &str = "eks-addon";
const ACCESS_ENTRY: &str = "eks-access-entry";
const NODEGROUP: &str = "eks-nodegroup";
const FARGATE: &str = "eks-fargate-profile";
const POD_IDENTITY: &str = "eks-pod-identity-association";
/// EC2's subnet records, read to report a cluster's VPC.
const EC2_SUBNET: &str = "subnet";
const DEFAULT_VERSION: &str = "1.32";
const TAGGED: [(&str, &str); 6] = [
    (CLUSTER, "arn"),
    (ADDON, "addonArn"),
    (ACCESS_ENTRY, "accessEntryArn"),
    (NODEGROUP, "nodegroupArn"),
    (FARGATE, "fargateProfileArn"),
    (POD_IDENTITY, "associationArn"),
];

/// Clusters, add-ons, access entries and policies, managed node groups, Fargate profiles and
/// pod identity associations. Everything is `ACTIVE` at once and every update `Successful`.
pub struct Eks {
    engine: CrudEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let _ = adapter;
    Arc::new(Eks {
        engine: CrudEngine::new(host),
        host: host.clone(),
    })
}

fn error(kind: ErrorKind, code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::NotFound, "ResourceNotFoundException", 404, msg)
}

fn in_use(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::Conflict, "ResourceInUseException", 409, msg)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    error(
        ErrorKind::InvalidArgument,
        "InvalidParameterException",
        400,
        msg,
    )
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn or(v: &Value, k: &str, default: Value) -> Value {
    v.get(k)
        .filter(|x| !x.is_null())
        .cloned()
        .unwrap_or(default)
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn parent(ctx: &RequestContext) -> String {
    let (a, r) = account_region(ctx);
    format!("{a}/{r}")
}

fn merge(dst: &mut Value, src: &Value) {
    if let (Some(d), Some(s)) = (dst.as_object_mut(), src.as_object()) {
        for (k, v) in s {
            if v.is_null() {
                continue;
            }
            match d.get_mut(k) {
                Some(existing) if existing.is_object() && v.is_object() => merge(existing, v),
                _ => {
                    d.insert(k.clone(), v.clone());
                }
            }
        }
    }
}

fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

impl Eks {
    fn now(&self) -> f64 {
        let t = self.host.clock.now();
        t.unix_timestamp() as f64 + f64::from(t.millisecond()) / 1000.0
    }

    fn arn(ctx: &RequestContext, path: &str) -> String {
        let (account, region) = account_region(ctx);
        format!("arn:aws:eks:{region}:{account}:{path}")
    }

    fn key(ctx: &RequestContext, parts: &[&str]) -> String {
        format!("{}/{}", parent(ctx), parts.join("/"))
    }

    fn get(&self, ctx: &RequestContext, ty: &str, parts: &[&str]) -> Option<CrudRecord> {
        self.engine.get(&ctx.sandbox, ty, &Self::key(ctx, parts))
    }

    fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        parts: &[&str],
        body: Value,
    ) -> Result<(), CloudError> {
        let t = CrudTarget {
            id: Self::key(ctx, parts),
            name: parts.last().copied().unwrap_or_default().to_string(),
            parent: parent(ctx),
        };
        match self.engine.create(&ctx.sandbox, ty, &t, body)? {
            Some(_) => Ok(()),
            None => Err(in_use(format!("{} already exists.", t.name))),
        }
    }

    fn cluster(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.get(ctx, CLUSTER, &[name])
            .ok_or_else(|| not_found(format!("No cluster found for name: {name}.")))
    }

    fn children(&self, ctx: &RequestContext, ty: &str, cluster: &str) -> Vec<CrudRecord> {
        let mut recs: Vec<CrudRecord> = self
            .engine
            .list(&ctx.sandbox, ty, &parent(ctx))
            .into_iter()
            .filter(|r| r.body["clusterName"] == cluster)
            .collect();
        recs.sort_by_key(|r| r.created);
        recs
    }

    fn token(&self, n: usize) -> String {
        self.host.ids.alnum(n).to_ascii_uppercase()
    }

    fn record_update(
        &self,
        ctx: &RequestContext,
        cluster: &str,
        kind: &str,
        params: Vec<(&str, Value)>,
        scope: (&str, &str),
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, cluster)?;
        let update = json!({
            "id": self.host.ids.uuid().to_string(),
            "status": "Successful",
            "type": kind,
            "params": params.into_iter().map(|(k, v)| json!({"type": k, "value": match v { Value::String(s) => s, other => other.to_string() }})).collect::<Vec<_>>(),
            "createdAt": self.now(),
            "errors": [],
            "_scope": format!("{}={}", scope.0, scope.1),
        });
        let mut body = rec.body.clone();
        let mut updates = body["_updates"].as_array().cloned().unwrap_or_default();
        updates.push(update.clone());
        body["_updates"] = json!(updates);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({ "update": public(update) }))
    }

    fn create_cluster(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "name");
        if name.is_empty() {
            return Err(invalid("Cluster name is required."));
        }
        if self.get(ctx, CLUSTER, &[name]).is_some() {
            return Err(in_use(format!("Cluster already exists with name: {name}")));
        }
        let (_, region) = account_region(ctx);
        let vpc_in = or(b, "resourcesVpcConfig", json!({}));
        let subnets = or(&vpc_in, "subnetIds", json!([]));
        let vpc_id = subnets
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .and_then(|s| {
                self.engine
                    .get(&ctx.sandbox, EC2_SUBNET, &format!("{}/{s}", parent(ctx)))
            })
            .map(|r| r.body["VpcId"].clone())
            .unwrap_or(Value::Null);
        let mut vpc = json!({
            "subnetIds": subnets,
            "securityGroupIds": or(&vpc_in, "securityGroupIds", json!([])),
            "clusterSecurityGroupId": format!("sg-{}", self.host.ids.alnum(17).to_ascii_lowercase()),
            "vpcId": vpc_id,
            "endpointPublicAccess": or(&vpc_in, "endpointPublicAccess", json!(true)),
            "endpointPrivateAccess": or(&vpc_in, "endpointPrivateAccess", json!(false)),
            "publicAccessCidrs": or(&vpc_in, "publicAccessCidrs", json!(["0.0.0.0/0"])),
        });
        if vpc["endpointPublicAccess"] == false {
            vpc["publicAccessCidrs"] = json!([]);
        }
        let mut network = json!({"serviceIpv4Cidr": "172.20.0.0/16", "ipFamily": "ipv4", "elasticLoadBalancing": {"enabled": false}});
        merge(&mut network, &or(b, "kubernetesNetworkConfig", json!({})));
        let mut access = json!({"authenticationMode": "CONFIG_MAP"});
        if let Some(a) = b.get("accessConfig") {
            if let Some(mode) = a.get("authenticationMode") {
                access["authenticationMode"] = mode.clone();
            }
        }
        let mut logging = json!({"clusterLogging": [{"types": ["api", "audit", "authenticator", "controllerManager", "scheduler"], "enabled": false}]});
        if let Some(l) = b.get("logging").filter(|l| !l.is_null()) {
            logging = l.clone();
        }
        let mut body = json!({
            "name": name,
            "arn": Self::arn(ctx, &format!("cluster/{name}")),
            "createdAt": self.now(),
            "version": or(b, "version", json!(DEFAULT_VERSION)),
            "endpoint": format!("https://{}.gr7.{region}.eks.amazonaws.com", self.token(32)),
            "roleArn": b["roleArn"],
            "resourcesVpcConfig": vpc,
            "kubernetesNetworkConfig": network,
            "logging": logging,
            "identity": {"oidc": {"issuer": format!("https://oidc.eks.{region}.amazonaws.com/id/{}", self.token(32))}},
            "status": "ACTIVE",
            "certificateAuthority": {"data": "LS0tLS1CRUdJTiBDRVJUSUZJQ0FURS0tLS0tCk1DTEUKLS0tLS1FTkQgQ0VSVElGSUNBVEUtLS0tLQo="},
            "platformVersion": "eks.1",
            "tags": or(b, "tags", json!({})),
            "accessConfig": access,
            "upgradePolicy": or(b, "upgradePolicy", json!({"supportType": "EXTENDED"})),
            "health": {"issues": []},
            "_updates": [],
        });
        for k in [
            "encryptionConfig",
            "zonalShiftConfig",
            "computeConfig",
            "storageConfig",
            "remoteNetworkConfig",
            "outpostConfig",
            "deletionProtection",
        ] {
            if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                body[k] = v.clone();
            }
        }
        self.insert(ctx, CLUSTER, &[name], body.clone())?;
        self.start_cluster(ctx, name);
        Ok(json!({ "cluster": self.observed(ctx, name, public(body)) }))
    }

    fn update_cluster_config(
        &self,
        ctx: &RequestContext,
        name: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, name)?;
        let mut body = rec.body.clone();
        let mut params = Vec::new();
        let mut kind = "ConfigUpdate";
        if let Some(v) = b.get("resourcesVpcConfig").filter(|v| v.is_object()) {
            merge(&mut body["resourcesVpcConfig"], v);
            kind = "EndpointAccessUpdate";
            params.push((
                "EndpointPublicAccess",
                body["resourcesVpcConfig"]["endpointPublicAccess"].clone(),
            ));
        }
        if let Some(v) = b.get("logging").filter(|v| v.is_object()) {
            body["logging"] = v.clone();
            kind = "LoggingUpdate";
            params.push(("ClusterLogging", v.clone()));
        }
        if let Some(v) = b.get("accessConfig").filter(|v| v.is_object()) {
            merge(&mut body["accessConfig"], v);
            kind = "AccessConfigUpdate";
            params.push((
                "AuthenticationMode",
                body["accessConfig"]["authenticationMode"].clone(),
            ));
        }
        for k in [
            "upgradePolicy",
            "zonalShiftConfig",
            "computeConfig",
            "kubernetesNetworkConfig",
            "storageConfig",
            "remoteNetworkConfig",
        ] {
            if let Some(v) = b.get(k).filter(|v| v.is_object()) {
                merge(&mut body[k], v);
            }
        }
        if let Some(v) = b.get("deletionProtection").filter(|v| !v.is_null()) {
            body["deletionProtection"] = v.clone();
        }
        self.engine.replace(&ctx.sandbox, rec, body)?;
        self.record_update(ctx, name, kind, params, ("cluster", name))
    }

    fn update_cluster_version(
        &self,
        ctx: &RequestContext,
        name: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, name)?;
        let mut body = rec.body.clone();
        body["version"] = b["version"].clone();
        self.engine.replace(&ctx.sandbox, rec, body)?;
        self.record_update(
            ctx,
            name,
            "VersionUpdate",
            vec![
                ("Version", b["version"].clone()),
                ("PlatformVersion", json!("eks.1")),
            ],
            ("cluster", name),
        )
    }

    fn delete_cluster(&self, ctx: &RequestContext, name: &str) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, name)?;
        if !self.children(ctx, NODEGROUP, name).is_empty()
            || !self.children(ctx, FARGATE, name).is_empty()
        {
            return Err(in_use(format!(
                "Cluster has nodegroups or fargate profiles attached: {name}"
            )));
        }
        if rec.body["deletionProtection"] == true {
            return Err(error(
                ErrorKind::InvalidArgument,
                "InvalidRequestException",
                400,
                "Cluster has deletion protection enabled.",
            ));
        }
        for ty in [ADDON, ACCESS_ENTRY, POD_IDENTITY] {
            for r in self.children(ctx, ty, name) {
                self.engine.delete(&ctx.sandbox, ty, &r.id);
            }
        }
        self.engine.delete(&ctx.sandbox, CLUSTER, &rec.id);
        self.stop_cluster(ctx, name);
        let mut c = public(rec.body);
        c["status"] = json!("DELETING");
        Ok(json!({ "cluster": c }))
    }

    fn describe_update(
        &self,
        ctx: &RequestContext,
        name: &str,
        id: &str,
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, name)?;
        rec.body["_updates"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|u| u["id"] == id)
            .map(|u| json!({ "update": public(u.clone()) }))
            .ok_or_else(|| not_found(format!("No update found for ID: {id}")))
    }

    fn list_updates(
        &self,
        ctx: &RequestContext,
        name: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let rec = self.cluster(ctx, name)?;
        let scope = match (input.query("nodegroupName"), input.query("addonName")) {
            (Some(n), _) => format!("nodegroup={n}"),
            (_, Some(a)) => format!("addon={a}"),
            _ => format!("cluster={name}"),
        };
        let ids: Vec<Value> = rec.body["_updates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|u| u["_scope"] == scope.as_str())
            .map(|u| u["id"].clone())
            .collect();
        Ok(json!({ "updateIds": ids }))
    }

    fn addon(
        &self,
        ctx: &RequestContext,
        op: &str,
        cluster: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let cl = self.cluster(ctx, cluster)?;
        let name = input
            .param("addonName")
            .unwrap_or_else(|| str_of(b, "addonName"))
            .to_string();
        let missing = || not_found(format!("No addon: {name} found in cluster: {cluster}"));
        match op {
            "CreateAddon" => {
                if self.get(ctx, ADDON, &[cluster, &name]).is_some() {
                    return Err(in_use(format!("Addon already exists with name: {name}")));
                }
                let now = self.now();
                let body = json!({
                    "addonName": name,
                    "clusterName": cluster,
                    "status": "ACTIVE",
                    "addonVersion": or(b, "addonVersion", json!(default_addon_version(&name, str_of(&cl.body, "version")))),
                    "health": {"issues": []},
                    "addonArn": Self::arn(ctx, &format!("addon/{cluster}/{name}/{}", self.host.ids.uuid())),
                    "createdAt": now,
                    "modifiedAt": now,
                    "serviceAccountRoleArn": b.get("serviceAccountRoleArn").cloned().unwrap_or(Value::Null),
                    "tags": or(b, "tags", json!({})),
                    "configurationValues": b.get("configurationValues").cloned().unwrap_or(Value::Null),
                    "podIdentityAssociations": [],
                });
                self.insert(ctx, ADDON, &[cluster, &name], body.clone())?;
                Ok(json!({ "addon": strip_nulls(body) }))
            }
            "DescribeAddon" => {
                let rec = self
                    .get(ctx, ADDON, &[cluster, &name])
                    .ok_or_else(missing)?;
                Ok(json!({ "addon": strip_nulls(rec.body) }))
            }
            "UpdateAddon" => {
                let rec = self
                    .get(ctx, ADDON, &[cluster, &name])
                    .ok_or_else(missing)?;
                let mut body = rec.body.clone();
                for k in [
                    "addonVersion",
                    "serviceAccountRoleArn",
                    "configurationValues",
                ] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                body["modifiedAt"] = json!(self.now());
                self.engine.replace(&ctx.sandbox, rec, body)?;
                self.record_update(
                    ctx,
                    cluster,
                    "AddonUpdate",
                    vec![("AddonVersion", or(b, "addonVersion", json!("")))],
                    ("addon", &name),
                )
            }
            "DeleteAddon" => {
                let rec = self
                    .get(ctx, ADDON, &[cluster, &name])
                    .ok_or_else(missing)?;
                self.engine.delete(&ctx.sandbox, ADDON, &rec.id);
                let mut a = strip_nulls(rec.body);
                a["status"] = json!("DELETING");
                Ok(json!({ "addon": a }))
            }
            _ => Ok(
                json!({ "addons": self.children(ctx, ADDON, cluster).iter().map(|r| r.body["addonName"].clone()).collect::<Vec<_>>() }),
            ),
        }
    }

    fn access_entry(
        &self,
        ctx: &RequestContext,
        op: &str,
        cluster: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let cl = self.cluster(ctx, cluster)?;
        let principal = input
            .param("principalArn")
            .unwrap_or_else(|| str_of(b, "principalArn"))
            .to_string();
        let missing = || {
            not_found("The specified principalArn could not be found. You can view your available access entries with 'list-access-entries'.")
        };
        if op == "CreateAccessEntry" {
            if cl.body["accessConfig"]["authenticationMode"] == "CONFIG_MAP" {
                return Err(error(ErrorKind::InvalidArgument, "InvalidRequestException", 400, "The cluster's authentication mode must be set to one of [API, API_AND_CONFIG_MAP] to perform this operation."));
            }
            if self
                .get(ctx, ACCESS_ENTRY, &[cluster, &principal])
                .is_some()
            {
                return Err(in_use(
                    "The specified access entry resource is already in use on this cluster.",
                ));
            }
            let (account, _) = account_region(ctx);
            let role = principal.rsplit('/').next().unwrap_or_default();
            let kind = if principal.contains(":role/") {
                "role"
            } else {
                "user"
            };
            let username = if kind == "role" {
                format!("arn:aws:sts::{account}:assumed-role/{role}/{{{{SessionName}}}}")
            } else {
                principal.clone()
            };
            let now = self.now();
            let body = json!({
                "clusterName": cluster,
                "principalArn": principal,
                "kubernetesGroups": or(b, "kubernetesGroups", json!([])),
                "accessEntryArn": Self::arn(ctx, &format!("access-entry/{cluster}/{kind}/{account}/{role}/{}", self.host.ids.uuid())),
                "createdAt": now,
                "modifiedAt": now,
                "tags": or(b, "tags", json!({})),
                "username": or(b, "username", json!(username)),
                "type": or(b, "type", json!("STANDARD")),
                "_policies": [],
            });
            self.insert(ctx, ACCESS_ENTRY, &[cluster, &principal], body.clone())?;
            return Ok(json!({ "accessEntry": public(body) }));
        }
        if op == "ListAccessEntries" {
            let list: Vec<Value> = self
                .children(ctx, ACCESS_ENTRY, cluster)
                .iter()
                .map(|r| r.body["principalArn"].clone())
                .collect();
            return Ok(json!({ "accessEntries": list }));
        }
        let rec = self
            .get(ctx, ACCESS_ENTRY, &[cluster, &principal])
            .ok_or_else(missing)?;
        let mut body = rec.body.clone();
        match op {
            "DescribeAccessEntry" => Ok(json!({ "accessEntry": public(rec.body) })),
            "UpdateAccessEntry" => {
                for k in ["kubernetesGroups", "username"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                body["modifiedAt"] = json!(self.now());
                self.engine.replace(&ctx.sandbox, rec, body.clone())?;
                Ok(json!({ "accessEntry": public(body) }))
            }
            "DeleteAccessEntry" => {
                self.engine.delete(&ctx.sandbox, ACCESS_ENTRY, &rec.id);
                Ok(json!({}))
            }
            "AssociateAccessPolicy" => {
                let now = self.now();
                let arn = str_of(b, "policyArn").to_string();
                let mut policies = body["_policies"].as_array().cloned().unwrap_or_default();
                let created = policies
                    .iter()
                    .find(|p| p["policyArn"] == arn.as_str())
                    .map_or(json!(now), |p| p["associatedAt"].clone());
                policies.retain(|p| p["policyArn"] != arn.as_str());
                let p = json!({"policyArn": arn, "accessScope": or(b, "accessScope", json!({"type": "cluster"})), "associatedAt": created, "modifiedAt": now});
                policies.push(p.clone());
                body["_policies"] = json!(policies);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(
                    json!({ "clusterName": cluster, "principalArn": principal, "associatedAccessPolicy": p }),
                )
            }
            "DisassociateAccessPolicy" => {
                let arn = input.param("policyArn").unwrap_or_default();
                let mut policies = body["_policies"].as_array().cloned().unwrap_or_default();
                let before = policies.len();
                policies.retain(|p| p["policyArn"] != arn);
                if policies.len() == before {
                    return Err(not_found(format!(
                        "The specified policy {arn} is not associated with the access entry."
                    )));
                }
                body["_policies"] = json!(policies);
                self.engine.replace(&ctx.sandbox, rec, body)?;
                Ok(json!({}))
            }
            _ => Ok(
                json!({ "clusterName": cluster, "principalArn": principal, "associatedAccessPolicies": body["_policies"] }),
            ),
        }
    }

    fn nodegroup(
        &self,
        ctx: &RequestContext,
        op: &str,
        cluster: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        let cl = self.cluster(ctx, cluster)?;
        let name = input
            .param("nodegroupName")
            .unwrap_or_else(|| str_of(b, "nodegroupName"))
            .to_string();
        let missing = || not_found(format!("No node group found for name: {name}."));
        match op {
            "CreateNodegroup" => {
                if self.get(ctx, NODEGROUP, &[cluster, &name]).is_some() {
                    return Err(in_use(format!(
                        "NodeGroup already exists with name {name} and cluster name {cluster}"
                    )));
                }
                let version = or(b, "version", cl.body["version"].clone());
                let has_template = b.get("launchTemplate").is_some_and(|v| !v.is_null());
                let now = self.now();
                let mut scaling = json!({"minSize": 1, "maxSize": 2, "desiredSize": 1});
                merge(&mut scaling, &or(b, "scalingConfig", json!({})));
                let mut body = json!({
                    "nodegroupName": name,
                    "nodegroupArn": Self::arn(ctx, &format!("nodegroup/{cluster}/{name}/{}", self.host.ids.uuid())),
                    "clusterName": cluster,
                    "version": version,
                    "releaseVersion": or(b, "releaseVersion", json!(format!("{}.0-20250101", version.as_str().unwrap_or(DEFAULT_VERSION)))),
                    "createdAt": now,
                    "modifiedAt": now,
                    "status": "ACTIVE",
                    "capacityType": or(b, "capacityType", json!("ON_DEMAND")),
                    "scalingConfig": scaling,
                    "instanceTypes": if has_template { b.get("instanceTypes").cloned().unwrap_or(Value::Null) } else { or(b, "instanceTypes", json!(["t3.medium"])) },
                    "subnets": or(b, "subnets", json!([])),
                    "amiType": or(b, "amiType", json!("AL2023_x86_64_STANDARD")),
                    "nodeRole": b["nodeRole"],
                    "labels": or(b, "labels", json!({})),
                    "taints": or(b, "taints", json!([])),
                    "resources": {"autoScalingGroups": [{"name": format!("eks-{name}-{}", self.host.ids.uuid())}]},
                    "health": {"issues": []},
                    "updateConfig": or(b, "updateConfig", json!({"maxUnavailable": 1})),
                    "tags": or(b, "tags", json!({})),
                });
                if !has_template {
                    body["diskSize"] = or(b, "diskSize", json!(20));
                }
                for k in ["launchTemplate", "remoteAccess", "nodeRepairConfig"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                if let Some(lt) = body.get_mut("launchTemplate") {
                    let lt_records =
                        self.engine
                            .list(&ctx.sandbox, "launch_template", &parent(ctx));
                    if let Some(r) = lt_records.iter().find(|r| {
                        r.body["LaunchTemplateId"] == lt["id"]
                            || r.body["LaunchTemplateName"] == lt["name"]
                    }) {
                        lt["id"] = r.body["LaunchTemplateId"].clone();
                        lt["name"] = r.body["LaunchTemplateName"].clone();
                        if lt.get("version").is_none_or(Value::is_null) {
                            lt["version"] = json!(r.body["DefaultVersionNumber"].to_string());
                        }
                    }
                }
                self.insert(ctx, NODEGROUP, &[cluster, &name], body.clone())?;
                Ok(json!({ "nodegroup": strip_nulls(body) }))
            }
            "DescribeNodegroup" => Ok(
                json!({ "nodegroup": strip_nulls(self.get(ctx, NODEGROUP, &[cluster, &name]).ok_or_else(missing)?.body) }),
            ),
            "UpdateNodegroupConfig" | "UpdateNodegroupVersion" => {
                let rec = self
                    .get(ctx, NODEGROUP, &[cluster, &name])
                    .ok_or_else(missing)?;
                let mut body = rec.body.clone();
                let kind = if op == "UpdateNodegroupVersion" {
                    let version = or(b, "version", cl.body["version"].clone());
                    body["version"] = version.clone();
                    body["releaseVersion"] = or(
                        b,
                        "releaseVersion",
                        json!(format!(
                            "{}.0-20250101",
                            version.as_str().unwrap_or(DEFAULT_VERSION)
                        )),
                    );
                    if let Some(lt) = b.get("launchTemplate").filter(|v| !v.is_null()) {
                        merge(&mut body["launchTemplate"], lt);
                    }
                    "VersionUpdate"
                } else {
                    for k in ["scalingConfig", "updateConfig", "nodeRepairConfig"] {
                        if let Some(v) = b.get(k).filter(|v| v.is_object()) {
                            merge(&mut body[k], v);
                        }
                    }
                    if let Some(l) = b.get("labels").filter(|v| v.is_object()) {
                        let labels = body["labels"].as_object_mut();
                        if let Some(labels) = labels {
                            for (k, v) in l["addOrUpdateLabels"].as_object().into_iter().flatten() {
                                labels.insert(k.clone(), v.clone());
                            }
                            for k in l["removeLabels"].as_array().into_iter().flatten() {
                                labels.remove(k.as_str().unwrap_or_default());
                            }
                        }
                    }
                    if let Some(t) = b.get("taints").filter(|v| v.is_object()) {
                        let mut taints = body["taints"].as_array().cloned().unwrap_or_default();
                        for r in t["removeTaints"].as_array().into_iter().flatten() {
                            taints.retain(|x| x["key"] != r["key"] || x["effect"] != r["effect"]);
                        }
                        for a in t["addOrUpdateTaints"].as_array().into_iter().flatten() {
                            taints.retain(|x| x["key"] != a["key"] || x["effect"] != a["effect"]);
                            taints.push(a.clone());
                        }
                        body["taints"] = json!(taints);
                    }
                    "ConfigUpdate"
                };
                body["modifiedAt"] = json!(self.now());
                self.engine.replace(&ctx.sandbox, rec, body)?;
                self.record_update(ctx, cluster, kind, vec![], ("nodegroup", &name))
            }
            "DeleteNodegroup" => {
                let rec = self
                    .get(ctx, NODEGROUP, &[cluster, &name])
                    .ok_or_else(missing)?;
                self.engine.delete(&ctx.sandbox, NODEGROUP, &rec.id);
                let mut n = strip_nulls(rec.body);
                n["status"] = json!("DELETING");
                Ok(json!({ "nodegroup": n }))
            }
            _ => Ok(
                json!({ "nodegroups": self.children(ctx, NODEGROUP, cluster).iter().map(|r| r.body["nodegroupName"].clone()).collect::<Vec<_>>() }),
            ),
        }
    }

    fn fargate(
        &self,
        ctx: &RequestContext,
        op: &str,
        cluster: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        self.cluster(ctx, cluster)?;
        let name = input
            .param("fargateProfileName")
            .unwrap_or_else(|| str_of(b, "fargateProfileName"))
            .to_string();
        let missing = || not_found(format!("No Fargate Profile found with name: {name}."));
        match op {
            "CreateFargateProfile" => {
                let body = json!({
                    "fargateProfileName": name,
                    "fargateProfileArn": Self::arn(ctx, &format!("fargateprofile/{cluster}/{name}/{}", self.host.ids.uuid())),
                    "clusterName": cluster,
                    "createdAt": self.now(),
                    "podExecutionRoleArn": b["podExecutionRoleArn"],
                    "subnets": or(b, "subnets", json!([])),
                    "selectors": or(b, "selectors", json!([])),
                    "status": "ACTIVE",
                    "tags": or(b, "tags", json!({})),
                    "health": {"issues": []},
                });
                self.insert(ctx, FARGATE, &[cluster, &name], body.clone())?;
                Ok(json!({ "fargateProfile": body }))
            }
            "DescribeFargateProfile" => Ok(
                json!({ "fargateProfile": self.get(ctx, FARGATE, &[cluster, &name]).ok_or_else(missing)?.body }),
            ),
            "DeleteFargateProfile" => {
                let rec = self
                    .get(ctx, FARGATE, &[cluster, &name])
                    .ok_or_else(missing)?;
                self.engine.delete(&ctx.sandbox, FARGATE, &rec.id);
                let mut p = rec.body;
                p["status"] = json!("DELETING");
                Ok(json!({ "fargateProfile": p }))
            }
            _ => Ok(
                json!({ "fargateProfileNames": self.children(ctx, FARGATE, cluster).iter().map(|r| r.body["fargateProfileName"].clone()).collect::<Vec<_>>() }),
            ),
        }
    }

    fn pod_identity(
        &self,
        ctx: &RequestContext,
        op: &str,
        cluster: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let b = &input.body;
        self.cluster(ctx, cluster)?;
        let id = input.param("associationId").unwrap_or_default().to_string();
        let missing = || not_found(format!("No Pod Identity Association found with id: {id}."));
        match op {
            "CreatePodIdentityAssociation" => {
                let (ns, sa) = (str_of(b, "namespace"), str_of(b, "serviceAccount"));
                if self
                    .children(ctx, POD_IDENTITY, cluster)
                    .iter()
                    .any(|r| r.body["namespace"] == ns && r.body["serviceAccount"] == sa)
                {
                    return Err(in_use(
                        "Association already exists for this service account.",
                    ));
                }
                let id = format!("a-{}", self.host.ids.alnum(17).to_ascii_lowercase());
                let now = self.now();
                let body = json!({
                    "clusterName": cluster,
                    "namespace": ns,
                    "serviceAccount": sa,
                    "roleArn": b["roleArn"],
                    "associationArn": Self::arn(ctx, &format!("podidentityassociation/{cluster}/{id}")),
                    "associationId": id,
                    "tags": or(b, "tags", json!({})),
                    "createdAt": now,
                    "modifiedAt": now,
                    "disableSessionTags": or(b, "disableSessionTags", json!(false)),
                });
                self.insert(ctx, POD_IDENTITY, &[cluster, &id], body.clone())?;
                Ok(json!({ "association": body }))
            }
            "DescribePodIdentityAssociation" => Ok(
                json!({ "association": self.get(ctx, POD_IDENTITY, &[cluster, &id]).ok_or_else(missing)?.body }),
            ),
            "UpdatePodIdentityAssociation" => {
                let rec = self
                    .get(ctx, POD_IDENTITY, &[cluster, &id])
                    .ok_or_else(missing)?;
                let mut body = rec.body.clone();
                for k in ["roleArn", "disableSessionTags", "targetRoleArn"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                body["modifiedAt"] = json!(self.now());
                self.engine.replace(&ctx.sandbox, rec, body.clone())?;
                Ok(json!({ "association": body }))
            }
            "DeletePodIdentityAssociation" => {
                let rec = self
                    .get(ctx, POD_IDENTITY, &[cluster, &id])
                    .ok_or_else(missing)?;
                self.engine.delete(&ctx.sandbox, POD_IDENTITY, &rec.id);
                Ok(json!({ "association": rec.body }))
            }
            _ => {
                let list: Vec<Value> = self
                    .children(ctx, POD_IDENTITY, cluster)
                    .iter()
                    .filter(|r| {
                        input
                            .query("namespace")
                            .is_none_or(|n| r.body["namespace"] == n)
                    })
                    .filter(|r| {
                        input
                            .query("serviceAccount")
                            .is_none_or(|s| r.body["serviceAccount"] == s)
                    })
                    .map(|r| {
                        let mut s = Map::new();
                        for k in [
                            "clusterName",
                            "namespace",
                            "serviceAccount",
                            "associationArn",
                            "associationId",
                        ] {
                            s.insert(k.into(), r.body[k].clone());
                        }
                        Value::Object(s)
                    })
                    .collect();
                Ok(json!({ "associations": list }))
            }
        }
    }

    fn by_arn(
        &self,
        ctx: &RequestContext,
        arn: &str,
    ) -> Result<(CrudRecord, &'static str), CloudError> {
        TAGGED
            .iter()
            .find_map(|(ty, field)| {
                self.engine
                    .list(&ctx.sandbox, ty, &parent(ctx))
                    .into_iter()
                    .find(|r| r.body[*field] == arn)
                    .map(|r| (r, *ty))
            })
            .ok_or_else(|| not_found(format!("Resource {arn} not found.")))
    }

    fn tags(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let arn = input.param("resourceArn").unwrap_or_default();
        let (rec, _) = self.by_arn(ctx, arn)?;
        let mut body = rec.body.clone();
        let mut tags = body["tags"].as_object().cloned().unwrap_or_default();
        match op {
            "TagResource" => {
                for (k, v) in input.body["tags"].as_object().into_iter().flatten() {
                    tags.insert(k.clone(), v.clone());
                }
            }
            "UntagResource" => {
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        tags.remove(v);
                    }
                }
            }
            _ => return Ok(json!({ "tags": tags })),
        }
        body["tags"] = Value::Object(tags);
        self.engine.replace(&ctx.sandbox, rec, body)?;
        Ok(json!({}))
    }

    fn handle(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let cluster = input
            .param("clusterName")
            .or_else(|| input.param("name"))
            .unwrap_or_default()
            .to_string();
        match op {
            "CreateCluster" => return self.create_cluster(ctx, &input.body),
            "DescribeCluster" => {
                let body = public(self.cluster(ctx, &cluster)?.body);
                return Ok(json!({ "cluster": self.observed(ctx, &cluster, body) }));
            }
            "UpdateClusterConfig" => return self.update_cluster_config(ctx, &cluster, &input.body),
            "UpdateClusterVersion" => {
                return self.update_cluster_version(ctx, &cluster, &input.body)
            }
            "DeleteCluster" => return self.delete_cluster(ctx, &cluster),
            "DescribeClusterVersions" => {
                let only_default = input.query("defaultOnly") == Some("true");
                let versions: Vec<Value> = ["1.33", DEFAULT_VERSION, "1.31", "1.30"]
                    .iter()
                    .filter(|v| !only_default || **v == DEFAULT_VERSION)
                    .map(|v| {
                        json!({"clusterVersion": v, "clusterType": "eks",
                            "defaultVersion": *v == DEFAULT_VERSION, "versionStatus": "STANDARD_SUPPORT"})
                    })
                    .collect();
                return Ok(json!({ "clusterVersions": versions }));
            }
            "ListClusters" => {
                let mut recs = self.engine.list(&ctx.sandbox, CLUSTER, &parent(ctx));
                recs.sort_by_key(|r| r.created);
                return Ok(
                    json!({ "clusters": recs.iter().map(|r| r.body["name"].clone()).collect::<Vec<_>>() }),
                );
            }
            "DescribeUpdate" => {
                return self.describe_update(
                    ctx,
                    &cluster,
                    input.param("updateId").unwrap_or_default(),
                )
            }
            "ListUpdates" => return self.list_updates(ctx, &cluster, input),
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                return self.tags(ctx, op, input)
            }
            "DescribeAddonVersions" => return Ok(addon_versions(input)),
            "ListAccessPolicies" => return Ok(access_policies()),
            _ => {}
        }
        if op.contains("Addon") {
            self.addon(ctx, op, &cluster, input)
        } else if op.contains("AccessEntr") || op.contains("AccessPolic") {
            self.access_entry(ctx, op, &cluster, input)
        } else if op.contains("Nodegroup") {
            self.nodegroup(ctx, op, &cluster, input)
        } else if op.contains("FargateProfile") {
            self.fargate(ctx, op, &cluster, input)
        } else if op.contains("PodIdentityAssociation") {
            self.pod_identity(ctx, op, &cluster, input)
        } else {
            Err(CloudError::not_implemented("eks", op))
        }
    }
}

fn strip_nulls(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, v| !v.is_null() && !k.starts_with('_'));
    }
    v
}

const ADDONS: [(&str, &str); 7] = [
    ("vpc-cni", "networking"),
    ("coredns", "networking"),
    ("kube-proxy", "networking"),
    ("aws-ebs-csi-driver", "storage"),
    ("aws-efs-csi-driver", "storage"),
    ("eks-pod-identity-agent", "security"),
    ("amazon-cloudwatch-observability", "observability"),
];

fn default_addon_version(name: &str, k8s: &str) -> String {
    let minor = k8s.split('.').nth(1).unwrap_or("32");
    match name {
        "kube-proxy" => format!("v{k8s}.0-eksbuild.1"),
        "coredns" => "v1.11.4-eksbuild.2".into(),
        "vpc-cni" => "v1.19.2-eksbuild.1".into(),
        _ => format!("v1.{minor}.0-eksbuild.1"),
    }
}

fn addon_versions(input: &OpInput) -> Value {
    let k8s = input.query("kubernetesVersion").unwrap_or(DEFAULT_VERSION);
    let addons: Vec<Value> = ADDONS
        .iter()
        .filter(|(n, _)| input.query("addonName").is_none_or(|a| a == *n))
        .map(|(n, ty)| {
            json!({
                "addonName": n,
                "type": ty,
                "owner": "aws",
                "publisher": "eks",
                "addonVersions": [{
                    "addonVersion": default_addon_version(n, k8s),
                    "architecture": ["amd64", "arm64"],
                    "compatibilities": [{"clusterVersion": k8s, "platformVersions": ["*"], "defaultVersion": true}],
                    "requiresConfiguration": false,
                }],
            })
        })
        .collect();
    json!({ "addons": addons })
}

fn access_policies() -> Value {
    let names = [
        "AmazonEKSClusterAdminPolicy",
        "AmazonEKSAdminPolicy",
        "AmazonEKSEditPolicy",
        "AmazonEKSViewPolicy",
        "AmazonEKSAdminViewPolicy",
    ];
    json!({ "accessPolicies": names.iter().map(|n| json!({"name": n, "arn": format!("arn:aws:eks::aws:cluster-access-policy/{n}")})).collect::<Vec<_>>() })
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Eks {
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
        Ok(OpOutput::json(self.handle(ctx, meta.name, &input)?))
    }
}
