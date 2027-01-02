#![forbid(unsafe_code)]

//! CodeBuild as a control plane: build projects and source credentials. MCLE runs no builds, so
//! starting one is refused.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

/// The members of a project a caller sets.
const MEMBERS: [&str; 20] = [
    "description",
    "source",
    "secondarySources",
    "sourceVersion",
    "secondarySourceVersions",
    "artifacts",
    "secondaryArtifacts",
    "cache",
    "environment",
    "serviceRole",
    "timeoutInMinutes",
    "queuedTimeoutInMinutes",
    "encryptionKey",
    "tags",
    "vpcConfig",
    "logsConfig",
    "fileSystemLocations",
    "buildBatchConfig",
    "concurrentBuildLimit",
    "autoRetryLimit",
];

const SOURCES: [&str; 9] = [
    "CODECOMMIT",
    "CODEPIPELINE",
    "GITHUB",
    "GITLAB",
    "GITLAB_SELF_MANAGED",
    "S3",
    "BITBUCKET",
    "GITHUB_ENTERPRISE",
    "NO_SOURCE",
];

const ENVIRONMENTS: [&str; 10] = [
    "WINDOWS_CONTAINER",
    "LINUX_CONTAINER",
    "LINUX_GPU_CONTAINER",
    "ARM_CONTAINER",
    "WINDOWS_SERVER_2019_CONTAINER",
    "WINDOWS_SERVER_2022_CONTAINER",
    "LINUX_LAMBDA_CONTAINER",
    "ARM_LAMBDA_CONTAINER",
    "LINUX_EC2",
    "ARM_EC2",
];

const NO_BUILDS: &str = "MCLE does not run builds: CodeBuild here only keeps project definitions";

pub struct CodeBuild {
    host: Host,
    projects: Store<Value>,
    credentials: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CodeBuild {
        host: host.clone(),
        projects: Store::new(host.state.clone(), "codebuild-projects"),
        credentials: Store::new(host.state.clone(), "codebuild-credentials"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidInputException")
}

fn exists(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceAlreadyExistsException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ResourceNotFoundException")
}

fn one_of(value: &Value, allowed: &[&str], what: &str) -> Result<(), CloudError> {
    match value.as_str() {
        Some(v) if allowed.contains(&v) => Ok(()),
        _ => Err(invalid(format!("Invalid {what}: {value}"))),
    }
}

fn check_source(source: &Value) -> Result<(), CloudError> {
    one_of(&source["type"], &SOURCES, "source type")?;
    let kind = source["type"].as_str().unwrap_or_default();
    let located = !matches!(kind, "CODEPIPELINE" | "NO_SOURCE");
    if located && source["location"].as_str().unwrap_or_default().is_empty() {
        return Err(invalid(format!(
            "Project source location is required for {kind}"
        )));
    }
    if kind == "NO_SOURCE" && source["buildspec"].as_str().unwrap_or_default().is_empty() {
        return Err(invalid(
            "A buildspec is required for a project with no source",
        ));
    }
    Ok(())
}

fn check_artifacts(artifacts: &Value) -> Result<(), CloudError> {
    one_of(
        &artifacts["type"],
        &["CODEPIPELINE", "S3", "NO_ARTIFACTS"],
        "artifacts type",
    )?;
    if artifacts["type"] == "S3"
        && artifacts["location"]
            .as_str()
            .unwrap_or_default()
            .is_empty()
    {
        return Err(invalid("S3 artifacts need a location"));
    }
    Ok(())
}

/// What a project must say, whether it is being made or changed.
fn check(project: &Value) -> Result<(), CloudError> {
    check_source(&project["source"])?;
    for s in project["secondarySources"].as_array().into_iter().flatten() {
        check_source(s)?;
    }
    check_artifacts(&project["artifacts"])?;
    for a in project["secondaryArtifacts"]
        .as_array()
        .into_iter()
        .flatten()
    {
        check_artifacts(a)?;
    }
    if (project["source"]["type"] == "CODEPIPELINE")
        != (project["artifacts"]["type"] == "CODEPIPELINE")
    {
        return Err(invalid(
            "CODEPIPELINE source and artifacts must be used together",
        ));
    }
    let env = &project["environment"];
    one_of(&env["type"], &ENVIRONMENTS, "environment type")?;
    if env["image"].as_str().unwrap_or_default().is_empty() {
        return Err(invalid("environment.image is required"));
    }
    if !env["computeType"]
        .as_str()
        .is_some_and(|c| c.starts_with("BUILD_") || c.starts_with("ATTRIBUTE_BASED"))
    {
        return Err(invalid("Invalid environment.computeType"));
    }
    if !project["serviceRole"]
        .as_str()
        .is_some_and(|r| r.starts_with("arn:aws:iam::") && r.contains(":role/"))
    {
        return Err(invalid("serviceRole must be an IAM role ARN"));
    }
    for (member, most) in [("timeoutInMinutes", 2160), ("queuedTimeoutInMinutes", 480)] {
        if !project[member]
            .as_u64()
            .is_some_and(|n| (5..=most).contains(&n))
        {
            return Err(invalid(format!("{member} must be between 5 and {most}")));
        }
    }
    let tags = project["tags"].as_array();
    if tags.is_some_and(|t| t.len() > 50) {
        return Err(invalid("at most 50 tags"));
    }
    for t in tags.into_iter().flatten() {
        if t["key"].as_str().unwrap_or_default().is_empty()
            || t["key"].as_str().is_some_and(|k| k.starts_with("aws:"))
        {
            return Err(invalid("Invalid tag key"));
        }
    }
    Ok(())
}

/// Sets `member` of `object` unless the caller did.
fn default(object: &mut Value, member: &str, value: Value) {
    if let Some(o) = object.as_object_mut() {
        o.entry(member).or_insert(value);
    }
}

fn fill(project: &mut Value) {
    default(project, "timeoutInMinutes", json!(60));
    default(project, "queuedTimeoutInMinutes", json!(480));
    default(project, "cache", json!({ "type": "NO_CACHE" }));
    default(project, "tags", json!([]));
    default(
        project,
        "logsConfig",
        json!({ "cloudWatchLogs": { "status": "ENABLED" },
                "s3Logs": { "status": "DISABLED", "encryptionDisabled": false } }),
    );
    let env = &mut project["environment"];
    if env.is_object() {
        default(env, "environmentVariables", json!([]));
        default(env, "privilegedMode", json!(false));
        default(env, "imagePullCredentialsType", json!("CODEBUILD"));
    }
}

fn set_members(project: &mut Value, body: &Value) {
    for member in MEMBERS {
        if let Some(v) = body.get(member).filter(|v| !v.is_null()) {
            project[member] = v.clone();
        }
    }
}

impl CodeBuild {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let prefix = format!("arn:aws:codebuild:{region}:{account}:");
        let sandbox = &ctx.sandbox;
        // A project is named by name or ARN.
        let key = |name: &str| match name.starts_with("arn:") {
            true => name.to_string(),
            false => format!("{prefix}project/{name}"),
        };
        let name_of = |member: &str| {
            body[member]
                .as_str()
                .filter(|n| !n.is_empty())
                .ok_or_else(|| invalid(format!("{member} is required")))
        };
        let project = |name: &str| {
            self.projects
                .get(sandbox, &key(name))
                .filter(|_| key(name).starts_with(&prefix))
                .ok_or_else(|| missing(format!("Project not found: {name}")))
        };
        Ok(match op {
            "CreateProject" => {
                let name = name_of("name")?;
                let ok = (2..=255).contains(&name.len())
                    && name.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
                if !ok {
                    return Err(invalid(format!("Invalid project name: {name}")));
                }
                if body["badgeEnabled"] == true {
                    return Err(invalid(
                        "MCLE serves no build badges; leave badgeEnabled false",
                    ));
                }
                let arn = key(name);
                if self.projects.get(sandbox, &arn).is_some() {
                    return Err(exists(format!("Project already exists: {arn}")));
                }
                let now = self.now();
                let mut p = json!({
                    "name": name,
                    "arn": arn,
                    "created": now,
                    "lastModified": now,
                    "badge": { "badgeEnabled": false },
                    "projectVisibility": "PRIVATE",
                    "encryptionKey": format!("arn:aws:kms:{region}:{account}:alias/aws/s3"),
                });
                set_members(&mut p, body);
                fill(&mut p);
                check(&p)?;
                self.projects.put(sandbox, &arn, &p)?;
                json!({ "project": p })
            }
            "UpdateProject" => {
                if body["badgeEnabled"] == true {
                    return Err(invalid(
                        "MCLE serves no build badges; leave badgeEnabled false",
                    ));
                }
                let mut p = project(name_of("name")?)?;
                set_members(&mut p, body);
                p["lastModified"] = json!(self.now());
                fill(&mut p);
                check(&p)?;
                let arn = p["arn"].as_str().unwrap_or_default().to_string();
                self.projects.put(sandbox, &arn, &p)?;
                json!({ "project": p })
            }
            "DeleteProject" => {
                let arn = key(name_of("name")?);
                if arn.starts_with(&prefix) {
                    self.projects.delete(sandbox, &arn);
                }
                json!({})
            }
            "BatchGetProjects" => {
                let names = body["names"]
                    .as_array()
                    .filter(|n| !n.is_empty() && n.len() <= 100)
                    .ok_or_else(|| invalid("names must list 1 to 100 projects"))?;
                let (mut found, mut lost) = (Vec::new(), Vec::new());
                for name in names.iter().filter_map(Value::as_str) {
                    match project(name) {
                        Ok(p) => found.push(p),
                        Err(_) => lost.push(name),
                    }
                }
                json!({ "projects": found, "projectsNotFound": lost })
            }
            "ListProjects" => {
                let mut all: Vec<Value> = self
                    .projects
                    .list(sandbox, &format!("{prefix}project/"))
                    .into_iter()
                    .map(|(_, p)| p)
                    .collect();
                let by = match body["sortBy"].as_str() {
                    None | Some("NAME") => "name",
                    Some("CREATED_TIME") => "created",
                    Some("LAST_MODIFIED_TIME") => "lastModified",
                    Some(other) => return Err(invalid(format!("Invalid sortBy: {other}"))),
                };
                all.sort_by(|a, b| match (a[by].as_f64(), b[by].as_f64()) {
                    (Some(x), Some(y)) => x.total_cmp(&y),
                    _ => a[by].as_str().cmp(&b[by].as_str()),
                });
                if body["sortOrder"] == "DESCENDING" {
                    all.reverse();
                }
                let from = match body["nextToken"].as_str() {
                    None => 0,
                    Some(t) => t
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n <= all.len())
                        .ok_or_else(|| invalid("Invalid nextToken"))?,
                };
                let names: Vec<&Value> = all
                    .iter()
                    .skip(from)
                    .take(100)
                    .map(|p| &p["name"])
                    .collect();
                let mut out = json!({ "projects": names });
                if from + 100 < all.len() {
                    out["nextToken"] = json!((from + 100).to_string());
                }
                out
            }
            "ImportSourceCredentials" => {
                // The token is never used, so it is not kept.
                name_of("token")?;
                let server = name_of("serverType")?;
                one_of(
                    &body["serverType"],
                    &[
                        "GITHUB",
                        "BITBUCKET",
                        "GITHUB_ENTERPRISE",
                        "GITLAB",
                        "GITLAB_SELF_MANAGED",
                    ],
                    "serverType",
                )?;
                one_of(
                    &body["authType"],
                    &[
                        "OAUTH",
                        "BASIC_AUTH",
                        "PERSONAL_ACCESS_TOKEN",
                        "CODECONNECTIONS",
                        "SECRETS_MANAGER",
                    ],
                    "authType",
                )?;
                if body["authType"] == "BASIC_AUTH" && server != "BITBUCKET" {
                    return Err(invalid("BASIC_AUTH is only for Bitbucket"));
                }
                let arn = format!(
                    "{prefix}token/{}",
                    server.to_ascii_lowercase().replace('_', "-")
                );
                if self.credentials.get(sandbox, &arn).is_some() && body["shouldOverwrite"] == false
                {
                    return Err(exists(format!("Credentials already exist for {server}")));
                }
                let info = json!({
                    "arn": arn, "serverType": server, "authType": body["authType"],
                });
                self.credentials.put(sandbox, &arn, &info)?;
                json!({ "arn": arn })
            }
            "ListSourceCredentials" => {
                let all: Vec<Value> = self
                    .credentials
                    .list(sandbox, &prefix)
                    .into_iter()
                    .map(|(_, c)| c)
                    .collect();
                json!({ "sourceCredentialsInfos": all })
            }
            "DeleteSourceCredentials" => {
                let arn = name_of("arn")?;
                if !arn.starts_with(&prefix) || self.credentials.get(sandbox, arn).is_none() {
                    return Err(missing(format!("No source credentials {arn}")));
                }
                self.credentials.delete(sandbox, arn);
                json!({ "arn": arn })
            }
            "ListBuilds" => json!({ "ids": [] }),
            "ListBuildsForProject" => {
                project(name_of("projectName")?)?;
                json!({ "ids": [] })
            }
            "BatchGetBuilds" | "BatchDeleteBuilds" => {
                let ids = body["ids"]
                    .as_array()
                    .filter(|i| !i.is_empty() && i.len() <= 100)
                    .ok_or_else(|| invalid("ids must list 1 to 100 builds"))?;
                if op == "BatchGetBuilds" {
                    json!({ "builds": [], "buildsNotFound": ids })
                } else {
                    let not: Vec<Value> = ids
                        .iter()
                        .map(|id| json!({ "id": id, "statusCode": "BUILD_NOT_FOUND" }))
                        .collect();
                    json!({ "buildsDeleted": [], "buildsNotDeleted": not })
                }
            }
            "StartBuild" | "StartBuildBatch" => {
                project(name_of("projectName")?)?;
                return Err(invalid(NO_BUILDS));
            }
            "RetryBuild" | "RetryBuildBatch" | "StartCommandExecution" | "StartSandbox" => {
                return Err(invalid(NO_BUILDS));
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodeBuild {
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
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(ctx, meta.name, &body).map(OpOutput::json)
    }
}
