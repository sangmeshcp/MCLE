#![forbid(unsafe_code)]

//! CodeDeploy as a control plane: applications, deployment groups and configurations. MCLE runs
//! no deployments, so creating one is refused.

mod configs;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const NO_DEPLOYMENTS: &str =
    "MCLE does not run deployments: CodeDeploy here only keeps applications and their groups";

/// The members of a deployment group a caller sets.
const MEMBERS: [&str; 16] = [
    "ec2TagFilters",
    "onPremisesInstanceTagFilters",
    "serviceRoleArn",
    "triggerConfigurations",
    "alarmConfiguration",
    "autoRollbackConfiguration",
    "outdatedInstancesStrategy",
    "deploymentStyle",
    "blueGreenDeploymentConfiguration",
    "loadBalancerInfo",
    "ec2TagSet",
    "ecsServices",
    "onPremisesTagSet",
    "terminationHookEnabled",
    "deploymentConfigName",
    "autoScalingGroups",
];

pub struct CodeDeploy {
    host: Host,
    apps: Store<Value>,
    groups: Store<Value>,
    configs: Store<Value>,
    tags: Store<Vec<Value>>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let s = host.state.clone();
    Arc::new(CodeDeploy {
        host: host.clone(),
        apps: Store::new(s.clone(), "codedeploy-applications"),
        groups: Store::new(s.clone(), "codedeploy-groups"),
        configs: Store::new(s.clone(), "codedeploy-configs"),
        tags: Store::new(s, "codedeploy-tags"),
        lock: Mutex::new(()),
    })
}

fn fail(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

/// A name member, refused with the codes `{what}NameRequired` and `Invalid{what}Name`.
fn name_of<'a>(body: &'a Value, member: &str, what: &str) -> Result<&'a str, CloudError> {
    let name = body[member]
        .as_str()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| {
            fail(
                &format!("{what}NameRequiredException"),
                format!("{member} is required"),
            )
        })?;
    let ok = name.len() <= 100
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+=,.@_-".contains(c));
    if !ok {
        return Err(fail(
            &format!("Invalid{what}NameException"),
            format!("Invalid name: {name}"),
        ));
    }
    Ok(name)
}

fn merge_tags(tags: &mut Vec<Value>, add: &Value) -> Result<(), CloudError> {
    for t in add.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") {
            return Err(fail("InvalidTagsToAddException", "Invalid tag"));
        }
        tags.retain(|have| have["Key"] != key);
        tags.push(t.clone());
    }
    if tags.len() > 50 {
        return Err(fail("InvalidTagsToAddException", "at most 50 tags"));
    }
    Ok(())
}

fn paged(names: Vec<String>, body: &Value, member: &str) -> Result<Value, CloudError> {
    let from = match body["nextToken"].as_str() {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= names.len())
            .ok_or_else(|| fail("InvalidNextTokenException", "Invalid nextToken"))?,
    };
    let total = names.len();
    let mut out = json!({});
    out[member] = names.into_iter().skip(from).take(100).collect();
    if from + 100 < total {
        out["nextToken"] = json!((from + 100).to_string());
    }
    Ok(out)
}

struct Place<'a> {
    ctx: &'a RequestContext,
    account: String,
    region: String,
}

impl Place<'_> {
    fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    fn arn(&self, rest: &str) -> String {
        format!("arn:aws:codedeploy:{}:{}:{rest}", self.region, self.account)
    }
}

impl CodeDeploy {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn app(&self, p: &Place, body: &Value) -> Result<Value, CloudError> {
        let name = name_of(body, "applicationName", "Application")?;
        self.apps.get(&p.ctx.sandbox, &p.key(name)).ok_or_else(|| {
            fail(
                "ApplicationDoesNotExistException",
                format!("No application found for name: {name}"),
            )
        })
    }

    fn group(&self, p: &Place, app: &str, name: &str) -> Result<Value, CloudError> {
        self.groups
            .get(&p.ctx.sandbox, &p.key(&format!("{app}/{name}")))
            .ok_or_else(|| {
                fail(
                    "DeploymentGroupDoesNotExistException",
                    format!("No deployment group {name} in {app}"),
                )
            })
    }

    fn config(&self, p: &Place, name: &str) -> Option<Value> {
        configs::builtin(name).or_else(|| self.configs.get(&p.ctx.sandbox, &p.key(name)))
    }

    /// Checks a deployment group and shapes the members AWS answers differently.
    fn check_group(&self, p: &Place, group: &mut Value, platform: &str) -> Result<(), CloudError> {
        if !group["serviceRoleArn"]
            .as_str()
            .is_some_and(|r| r.starts_with("arn:aws:iam::") && r.contains(":role/"))
        {
            return Err(fail(
                "InvalidRoleException",
                "serviceRoleArn must be a role ARN",
            ));
        }
        let name = group["deploymentConfigName"].as_str().unwrap_or_default();
        let config = self.config(p, name).ok_or_else(|| {
            fail(
                "DeploymentConfigDoesNotExistException",
                format!("No deployment configuration {name}"),
            )
        })?;
        if config["computePlatform"] != platform {
            return Err(fail(
                "InvalidDeploymentConfigNameException",
                format!("{name} is not for the {platform} platform"),
            ));
        }
        if !group["ec2TagFilters"].is_null() && !group["ec2TagSet"].is_null() {
            return Err(fail(
                "InvalidEC2TagCombinationException",
                "give ec2TagFilters or ec2TagSet",
            ));
        }
        if !group["onPremisesInstanceTagFilters"].is_null() && !group["onPremisesTagSet"].is_null()
        {
            return Err(fail(
                "InvalidOnPremisesTagCombinationException",
                "give onPremisesInstanceTagFilters or onPremisesTagSet",
            ));
        }
        if platform == "ECS" {
            if group["ecsServices"].as_array().is_none_or(|s| s.len() != 1) {
                return Err(fail(
                    "InvalidECSServiceException",
                    "an ECS deployment group names one ECS service",
                ));
            }
            if group["deploymentStyle"]["deploymentType"] != "BLUE_GREEN" {
                return Err(fail(
                    "InvalidDeploymentStyleException",
                    "ECS deployments are BLUE_GREEN",
                ));
            }
        }
        let groups = group["autoScalingGroups"].as_array().map(|a| {
            a.iter()
                .map(|g| match g.as_str() {
                    Some(name) => json!({ "name": name }),
                    None => g.clone(),
                })
                .collect::<Vec<_>>()
        });
        group["autoScalingGroups"] = json!(groups.unwrap_or_default());
        Ok(())
    }

    fn run(&self, p: &Place, op: &str, body: &Value) -> Result<Value, CloudError> {
        let sandbox = &p.ctx.sandbox;
        Ok(match op {
            "CreateApplication" => {
                let name = name_of(body, "applicationName", "Application")?;
                let platform = body["computePlatform"].as_str().unwrap_or("Server");
                if !["Server", "Lambda", "ECS"].contains(&platform) {
                    return Err(fail("InvalidComputePlatformException", "Invalid platform"));
                }
                if self.apps.get(sandbox, &p.key(name)).is_some() {
                    return Err(fail(
                        "ApplicationAlreadyExistsException",
                        format!("Application {name} already exists"),
                    ));
                }
                let mut tags = Vec::new();
                merge_tags(&mut tags, &body["tags"])?;
                let id = self.host.ids.uuid().to_string();
                let app = json!({
                    "applicationId": id,
                    "applicationName": name,
                    "createTime": self.now(),
                    "computePlatform": platform,
                    "linkedToGitHub": false,
                });
                self.apps.put(sandbox, &p.key(name), &app)?;
                self.tags
                    .put(sandbox, &p.arn(&format!("application:{name}")), &tags)?;
                json!({ "applicationId": id })
            }
            "GetApplication" => json!({ "application": self.app(p, body)? }),
            "BatchGetApplications" => {
                let mut out = Vec::new();
                for name in body["applicationNames"].as_array().into_iter().flatten() {
                    out.push(self.app(p, &json!({ "applicationName": name }))?);
                }
                json!({ "applicationsInfo": out })
            }
            "ListApplications" => {
                let prefix = p.key("");
                let names = self
                    .apps
                    .list(sandbox, &prefix)
                    .into_iter()
                    .map(|(k, _)| k[prefix.len()..].to_string())
                    .collect();
                paged(names, body, "applications")?
            }
            "UpdateApplication" => {
                let mut app = self.app(p, body)?;
                let old = app["applicationName"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if body["newApplicationName"].is_null() {
                    return Ok(json!({}));
                }
                let new = name_of(body, "newApplicationName", "Application")?;
                if new == old {
                    return Ok(json!({}));
                }
                if self.apps.get(sandbox, &p.key(new)).is_some() {
                    return Err(fail(
                        "ApplicationAlreadyExistsException",
                        format!("Application {new} already exists"),
                    ));
                }
                app["applicationName"] = json!(new);
                self.apps.put(sandbox, &p.key(new), &app)?;
                self.apps.delete(sandbox, &p.key(&old));
                let prefix = p.key(&format!("{old}/"));
                for (k, mut g) in self.groups.list(sandbox, &prefix) {
                    let name = k[prefix.len()..].to_string();
                    g["applicationName"] = json!(new);
                    self.groups
                        .put(sandbox, &p.key(&format!("{new}/{name}")), &g)?;
                    self.groups.delete(sandbox, &k);
                    self.move_tags(
                        p,
                        &format!("deploymentgroup:{old}/{name}"),
                        &format!("deploymentgroup:{new}/{name}"),
                    )?;
                }
                self.move_tags(
                    p,
                    &format!("application:{old}"),
                    &format!("application:{new}"),
                )?;
                json!({})
            }
            "DeleteApplication" => {
                let name = name_of(body, "applicationName", "Application")?;
                let prefix = p.key(&format!("{name}/"));
                for (k, _) in self.groups.list(sandbox, &prefix) {
                    let group = &k[prefix.len()..];
                    self.tags
                        .delete(sandbox, &p.arn(&format!("deploymentgroup:{name}/{group}")));
                    self.groups.delete(sandbox, &k);
                }
                self.tags
                    .delete(sandbox, &p.arn(&format!("application:{name}")));
                self.apps.delete(sandbox, &p.key(name));
                json!({})
            }
            "CreateDeploymentGroup" => {
                let app = self.app(p, body)?;
                let app_name = app["applicationName"].as_str().unwrap_or_default();
                let platform = app["computePlatform"].as_str().unwrap_or("Server");
                let name = name_of(body, "deploymentGroupName", "DeploymentGroup")?;
                if self.group(p, app_name, name).is_ok() {
                    return Err(fail(
                        "DeploymentGroupAlreadyExistsException",
                        format!("Deployment group {name} already exists"),
                    ));
                }
                let id = self.host.ids.uuid().to_string();
                let default_config = match platform {
                    "Lambda" => "CodeDeployDefault.LambdaAllAtOnce",
                    "ECS" => "CodeDeployDefault.ECSAllAtOnce",
                    _ => "CodeDeployDefault.OneAtATime",
                };
                let mut group = json!({
                    "applicationName": app_name,
                    "deploymentGroupId": id,
                    "deploymentGroupName": name,
                    "computePlatform": platform,
                    "deploymentConfigName": default_config,
                    "deploymentStyle": {
                        "deploymentType": "IN_PLACE",
                        "deploymentOption": "WITHOUT_TRAFFIC_CONTROL",
                    },
                    "outdatedInstancesStrategy": "UPDATE",
                });
                for m in MEMBERS {
                    if !body[m].is_null() {
                        group[m] = body[m].clone();
                    }
                }
                self.check_group(p, &mut group, platform)?;
                let mut tags = Vec::new();
                merge_tags(&mut tags, &body["tags"])?;
                self.groups
                    .put(sandbox, &p.key(&format!("{app_name}/{name}")), &group)?;
                self.tags.put(
                    sandbox,
                    &p.arn(&format!("deploymentgroup:{app_name}/{name}")),
                    &tags,
                )?;
                json!({ "deploymentGroupId": id })
            }
            "GetDeploymentGroup" => {
                let app = self.app(p, body)?;
                let name = name_of(body, "deploymentGroupName", "DeploymentGroup")?;
                let app_name = app["applicationName"].as_str().unwrap_or_default();
                json!({ "deploymentGroupInfo": self.group(p, app_name, name)? })
            }
            "ListDeploymentGroups" => {
                let app = self.app(p, body)?;
                let app_name = app["applicationName"].as_str().unwrap_or_default();
                let prefix = p.key(&format!("{app_name}/"));
                let names = self
                    .groups
                    .list(sandbox, &prefix)
                    .into_iter()
                    .map(|(k, _)| k[prefix.len()..].to_string())
                    .collect();
                let mut out = paged(names, body, "deploymentGroups")?;
                out["applicationName"] = json!(app_name);
                out
            }
            "UpdateDeploymentGroup" => {
                let app = self.app(p, body)?;
                let app_name = app["applicationName"].as_str().unwrap_or_default();
                let platform = app["computePlatform"].as_str().unwrap_or("Server");
                let current = name_of(body, "currentDeploymentGroupName", "DeploymentGroup")?;
                let mut group = self.group(p, app_name, current)?;
                let new = match body["newDeploymentGroupName"].as_str() {
                    Some(_) => name_of(body, "newDeploymentGroupName", "DeploymentGroup")?,
                    None => current,
                };
                if new != current && self.group(p, app_name, new).is_ok() {
                    return Err(fail(
                        "DeploymentGroupAlreadyExistsException",
                        format!("Deployment group {new} already exists"),
                    ));
                }
                for m in MEMBERS {
                    if !body[m].is_null() {
                        group[m] = body[m].clone();
                    }
                }
                group["deploymentGroupName"] = json!(new);
                self.check_group(p, &mut group, platform)?;
                self.groups
                    .put(sandbox, &p.key(&format!("{app_name}/{new}")), &group)?;
                if new != current {
                    self.groups
                        .delete(sandbox, &p.key(&format!("{app_name}/{current}")));
                    self.move_tags(
                        p,
                        &format!("deploymentgroup:{app_name}/{current}"),
                        &format!("deploymentgroup:{app_name}/{new}"),
                    )?;
                }
                json!({ "hooksNotCleanedUp": [] })
            }
            "DeleteDeploymentGroup" => {
                let app = name_of(body, "applicationName", "Application")?;
                let name = name_of(body, "deploymentGroupName", "DeploymentGroup")?;
                self.groups
                    .delete(sandbox, &p.key(&format!("{app}/{name}")));
                self.tags
                    .delete(sandbox, &p.arn(&format!("deploymentgroup:{app}/{name}")));
                json!({ "hooksNotCleanedUp": [] })
            }
            "CreateDeploymentConfig" => {
                let name = name_of(body, "deploymentConfigName", "DeploymentConfig")?;
                if self.config(p, name).is_some() {
                    return Err(fail(
                        "DeploymentConfigAlreadyExistsException",
                        format!("Deployment configuration {name} already exists"),
                    ));
                }
                if name.starts_with("CodeDeployDefault.") {
                    return Err(fail(
                        "InvalidDeploymentConfigNameException",
                        "CodeDeployDefault. names are reserved",
                    ));
                }
                let platform = body["computePlatform"].as_str().unwrap_or("Server");
                if !["Server", "Lambda", "ECS"].contains(&platform) {
                    return Err(fail("InvalidComputePlatformException", "Invalid platform"));
                }
                let id = self.host.ids.uuid().to_string();
                let mut config = json!({
                    "deploymentConfigId": id,
                    "deploymentConfigName": name,
                    "computePlatform": platform,
                    "createTime": self.now(),
                });
                if platform == "Server" {
                    let hosts = &body["minimumHealthyHosts"];
                    let valid =
                        matches!(hosts["type"].as_str(), Some("HOST_COUNT" | "FLEET_PERCENT"))
                            && hosts["value"]
                                .as_u64()
                                .is_some_and(|v| hosts["type"] == "HOST_COUNT" || v < 100);
                    if !valid {
                        return Err(fail(
                            "InvalidMinimumHealthyHostValueException",
                            "minimumHealthyHosts needs a type and a value",
                        ));
                    }
                    config["minimumHealthyHosts"] = hosts.clone();
                    if !body["zonalConfig"].is_null() {
                        config["zonalConfig"] = body["zonalConfig"].clone();
                    }
                } else {
                    let routing = &body["trafficRoutingConfig"];
                    let member = match routing["type"].as_str() {
                        Some("AllAtOnce") => None,
                        Some("TimeBasedCanary") => Some("timeBasedCanary"),
                        Some("TimeBasedLinear") => Some("timeBasedLinear"),
                        _ => Some(""),
                    };
                    if member.is_some_and(|m| !routing[m].is_object()) {
                        return Err(fail(
                            "InvalidTrafficRoutingConfigurationException",
                            "trafficRoutingConfig does not say how traffic moves",
                        ));
                    }
                    config["trafficRoutingConfig"] = routing.clone();
                }
                self.configs.put(sandbox, &p.key(name), &config)?;
                json!({ "deploymentConfigId": id })
            }
            "GetDeploymentConfig" => {
                let name = name_of(body, "deploymentConfigName", "DeploymentConfig")?;
                let config = self.config(p, name).ok_or_else(|| {
                    fail(
                        "DeploymentConfigDoesNotExistException",
                        format!("No deployment configuration {name}"),
                    )
                })?;
                json!({ "deploymentConfigInfo": config })
            }
            "ListDeploymentConfigs" => {
                let prefix = p.key("");
                let mut names = configs::builtin_names();
                names.extend(
                    self.configs
                        .list(sandbox, &prefix)
                        .into_iter()
                        .map(|(k, _)| k[prefix.len()..].to_string()),
                );
                paged(names, body, "deploymentConfigsList")?
            }
            "DeleteDeploymentConfig" => {
                let name = name_of(body, "deploymentConfigName", "DeploymentConfig")?;
                if configs::builtin(name).is_some() {
                    return Err(fail(
                        "InvalidOperationException",
                        "AWS's own configurations cannot be deleted",
                    ));
                }
                let used = self
                    .groups
                    .list(sandbox, &p.key(""))
                    .iter()
                    .any(|(_, g)| g["deploymentConfigName"] == name);
                if used {
                    return Err(fail(
                        "DeploymentConfigInUseException",
                        format!("{name} is used by a deployment group"),
                    ));
                }
                self.configs.delete(sandbox, &p.key(name));
                json!({})
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let arn = body["ResourceArn"].as_str().ok_or_else(|| {
                    fail("ResourceArnRequiredException", "ResourceArn is required")
                })?;
                // A client that never learned its account leaves it out of the ARN.
                let arn = &arn.replacen(
                    &format!(":{}::", p.region),
                    &format!(":{}:{}:", p.region, p.account),
                    1,
                );
                let mut tags = self
                    .tags
                    .get(sandbox, arn)
                    .filter(|_| arn.starts_with(&p.arn("")))
                    .ok_or_else(|| fail("InvalidArnException", format!("No resource {arn}")))?;
                match op {
                    "ListTagsForResource" => return Ok(json!({ "Tags": tags })),
                    "TagResource" => merge_tags(&mut tags, &body["Tags"])?,
                    _ => {
                        let keys = body["TagKeys"]
                            .as_array()
                            .ok_or_else(|| fail("TagRequiredException", "TagKeys is required"))?;
                        tags.retain(|t| !keys.contains(&t["Key"]));
                    }
                }
                self.tags.put(sandbox, arn, &tags)?;
                json!({})
            }
            "ListDeployments" => {
                if !body["applicationName"].is_null() {
                    let app = self.app(p, body)?;
                    if !body["deploymentGroupName"].is_null() {
                        let name = name_of(body, "deploymentGroupName", "DeploymentGroup")?;
                        self.group(p, app["applicationName"].as_str().unwrap_or_default(), name)?;
                    }
                }
                json!({ "deployments": [] })
            }
            "GetDeployment" | "StopDeployment" | "ContinueDeployment" => {
                let id = body["deploymentId"]
                    .as_str()
                    .ok_or_else(|| fail("DeploymentIdRequiredException", "deploymentId"))?;
                return Err(fail(
                    "DeploymentDoesNotExistException",
                    format!("No deployment {id}"),
                ));
            }
            "CreateDeployment" => {
                self.app(p, body)?;
                return Err(fail("InvalidOperationException", NO_DEPLOYMENTS));
            }
            _ => return Err(CloudError::not_implemented(&p.ctx.service, &p.ctx.op)),
        })
    }

    fn move_tags(&self, p: &Place, from: &str, to: &str) -> Result<(), CloudError> {
        let sandbox = &p.ctx.sandbox;
        if let Some(tags) = self.tags.get(sandbox, &p.arn(from)) {
            self.tags.put(sandbox, &p.arn(to), &tags)?;
            self.tags.delete(sandbox, &p.arn(from));
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodeDeploy {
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
        let body: Value = match input.body {
            Value::Null => Value::Object(Map::new()),
            v => v,
        };
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let place = Place {
            ctx,
            account,
            region,
        };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(&place, meta.name, &body).map(OpOutput::json)
    }
}
