#![forbid(unsafe_code)]
//! Amplify Hosting: apps, branches, backend environments and webhooks, as records.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::targets;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};

const STAGES: [&str; 5] = [
    "PRODUCTION",
    "BETA",
    "DEVELOPMENT",
    "EXPERIMENTAL",
    "PULL_REQUEST",
];
const PLATFORMS: [&str; 3] = ["WEB", "WEB_DYNAMIC", "WEB_COMPUTE"];

/// What both an app and a branch keep as sent.
const APP_MEMBERS: [&str; 16] = [
    "name",
    "description",
    "repository",
    "platform",
    "computeRoleArn",
    "iamServiceRoleArn",
    "environmentVariables",
    "enableBranchAutoBuild",
    "enableBranchAutoDeletion",
    "customRules",
    "buildSpec",
    "customHeaders",
    "enableAutoBranchCreation",
    "autoBranchCreationPatterns",
    "autoBranchCreationConfig",
    "jobConfig",
];

const BRANCH_MEMBERS: [&str; 16] = [
    "description",
    "stage",
    "framework",
    "enableNotification",
    "enableAutoBuild",
    "enableSkewProtection",
    "environmentVariables",
    "enablePerformanceMode",
    "buildSpec",
    "ttl",
    "displayName",
    "enablePullRequestPreview",
    "pullRequestEnvironmentName",
    "backendEnvironmentArn",
    "backend",
    "computeRoleArn",
];

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Amplify {
        host: host.clone(),
        records: Store::new(host.state.clone(), "amplify"),
        lock: Mutex::new(()),
    })
}

struct Amplify {
    host: Host,
    /// Keys are `{account}/{region}/{appId}` for an app and, below it, `/branch/{name}`,
    /// `/backend/{name}` and `/webhook/{id}`.
    records: Store<Value>,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

fn missing(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code(code)
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

fn check(b: &Value) -> Result<(), CloudError> {
    if b["enableBasicAuth"] == true
        || b["basicAuthCredentials"]
            .as_str()
            .is_some_and(|c| !c.is_empty())
    {
        return Err(invalid(
            "MCLE serves no site, so it does not take basic auth settings",
        ));
    }
    for (member, allowed) in [("platform", &PLATFORMS[..]), ("stage", &STAGES[..])] {
        if b[member].as_str().is_some_and(|v| !allowed.contains(&v)) {
            return Err(invalid(format!(
                "{member} must be one of {}",
                allowed.join(", ")
            )));
        }
    }
    Ok(())
}

fn copy(from: &Value, to: &mut Value, members: &[&str]) {
    for m in members {
        if !from[*m].is_null() {
            to[*m] = from[*m].clone();
        }
    }
}

/// A record without the members only MCLE reads.
fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => 50,
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("maxResults must be from 1 to 100"))?,
    };
    let start: usize = match input.query("nextToken") {
        None | Some("") => 0,
        Some(t) => t.parse().map_err(|_| invalid("Invalid nextToken"))?,
    };
    let total = items.len();
    let taken: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let end = start + taken.len();
    let mut out = json!({ member: taken });
    if end < total {
        out["nextToken"] = json!(end.to_string());
    }
    Ok(out)
}

struct Place<'a> {
    ctx: &'a RequestContext,
    /// `{account}/{region}`.
    prefix: String,
    arn: String,
}

impl<'a> Place<'a> {
    fn of(ctx: &'a RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        Place {
            ctx,
            prefix: format!("{account}/{region}"),
            arn: format!("arn:aws:amplify:{region}:{account}:apps"),
        }
    }
}

impl Amplify {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn get(&self, place: &Place, key: &str) -> Option<Value> {
        self.records.get(&place.ctx.sandbox, key)
    }

    fn put(&self, place: &Place, key: &str, v: &Value) -> Result<(), CloudError> {
        self.records.put(&place.ctx.sandbox, key, v)
    }

    fn delete_under(&self, place: &Place, prefix: &str) {
        for (key, _) in self.records.list(&place.ctx.sandbox, prefix) {
            self.records.delete(&place.ctx.sandbox, &key);
        }
    }

    /// The records of one kind below `app`.
    fn children(&self, place: &Place, app: &str, kind: &str) -> Vec<Value> {
        let prefix = format!("{}/{app}/{kind}/", place.prefix);
        self.records
            .list(&place.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(_, v)| view(&v))
            .collect()
    }

    fn app(&self, place: &Place, id: &str) -> Result<(String, Value), CloudError> {
        let key = format!("{}/{id}", place.prefix);
        match self.get(place, &key) {
            Some(app) => Ok((key, app)),
            None => Err(missing("NotFoundException", format!("App {id} not found."))),
        }
    }

    fn child(
        &self,
        place: &Place,
        app: &str,
        kind: &str,
        name: &str,
    ) -> Result<(String, Value), CloudError> {
        let (key, _) = self.app(place, app)?;
        let key = format!("{key}/{kind}/{name}");
        match self.get(place, &key) {
            Some(v) => Ok((key, v)),
            None => Err(missing(
                "NotFoundException",
                format!("{kind} {name} not found."),
            )),
        }
    }

    fn webhook(&self, place: &Place, id: &str) -> Result<(String, Value), CloudError> {
        self.records
            .list(&place.ctx.sandbox, &format!("{}/", place.prefix))
            .into_iter()
            .find(|(k, _)| k.ends_with(&format!("/webhook/{id}")))
            .ok_or_else(|| missing("NotFoundException", format!("Webhook {id} not found.")))
    }

    /// The app or branch an ARN names.
    fn tagged(&self, place: &Place, arn: &str) -> Result<(String, Value), CloudError> {
        let not_found = || missing("ResourceNotFoundException", format!("{arn} not found."));
        let rest = arn
            .strip_prefix(&place.arn)
            .and_then(|r| r.strip_prefix('/'))
            .ok_or_else(not_found)?;
        let key = match rest.split_once("/branches/") {
            Some((app, branch)) => format!("{}/{app}/branch/{branch}", place.prefix),
            None => format!("{}/{rest}", place.prefix),
        };
        let record = self.get(place, &key).ok_or_else(not_found)?;
        Ok((key, record))
    }

    fn call(&self, place: &Place, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let b = &input.body;
        let app_id = input.param("appId").unwrap_or_default();
        let branch = input.param("branchName").unwrap_or_default();
        let environment = input.param("environmentName").unwrap_or_default();
        let hook = input.param("webhookId").unwrap_or_default();
        let now = self.now();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        match op {
            "CreateApp" => {
                check(b)?;
                required(b, "name")?;
                let id = format!(
                    "d{}",
                    self.host
                        .ids
                        .pick_alphabet(13, b"abcdefghijklmnopqrstuvwxyz0123456789")
                );
                let mut app = json!({
                    "appId": id,
                    "appArn": format!("{}/{id}", place.arn),
                    "description": "",
                    "repository": "",
                    "platform": "WEB",
                    "environmentVariables": {},
                    "enableBranchAutoBuild": false,
                    "enableBranchAutoDeletion": false,
                    "enableBasicAuth": false,
                    "enableAutoBranchCreation": false,
                    "customRules": [],
                    "defaultDomain": format!("{id}.amplifyapp.com"),
                    "tags": b.get("tags").cloned().unwrap_or(json!({})),
                    "createTime": now,
                    "updateTime": now,
                });
                copy(b, &mut app, &APP_MEMBERS);
                self.put(place, &format!("{}/{id}", place.prefix), &app)?;
                Ok(json!({ "app": view(&app) }))
            }
            "GetApp" => Ok(json!({ "app": view(&self.app(place, app_id)?.1) })),
            "ListApps" => {
                let items = self
                    .records
                    .list(&place.ctx.sandbox, &format!("{}/", place.prefix))
                    .into_iter()
                    .filter(|(k, _)| k.matches('/').count() == 2)
                    .map(|(_, v)| view(&v))
                    .collect();
                page(input, "apps", items)
            }
            "UpdateApp" => {
                check(b)?;
                let (key, mut app) = self.app(place, app_id)?;
                copy(b, &mut app, &APP_MEMBERS);
                app["updateTime"] = json!(now);
                self.put(place, &key, &app)?;
                Ok(json!({ "app": view(&app) }))
            }
            "DeleteApp" => {
                let (key, app) = self.app(place, app_id)?;
                self.delete_under(place, &format!("{key}/"));
                self.records.delete(&place.ctx.sandbox, &key);
                Ok(json!({ "app": view(&app) }))
            }
            "CreateBranch" => {
                check(b)?;
                let name = required(b, "branchName")?;
                let (app_key, _) = self.app(place, app_id)?;
                let key = format!("{app_key}/branch/{name}");
                if self.get(place, &key).is_some() {
                    return Err(invalid(format!("Branch {name} already exists.")));
                }
                let mut record = json!({
                    "branchName": name,
                    "branchArn": format!("{}/{app_id}/branches/{name}", place.arn),
                    "description": "",
                    "stage": "NONE",
                    "displayName": name,
                    "framework": "",
                    "enableNotification": false,
                    "enableAutoBuild": true,
                    "enableBasicAuth": false,
                    "enablePullRequestPreview": false,
                    "environmentVariables": {},
                    "customDomains": [],
                    "activeJobId": "",
                    "totalNumberOfJobs": "0",
                    "ttl": "5",
                    "tags": b.get("tags").cloned().unwrap_or(json!({})),
                    "createTime": now,
                    "updateTime": now,
                });
                copy(b, &mut record, &BRANCH_MEMBERS);
                self.put(place, &key, &record)?;
                Ok(json!({ "branch": view(&record) }))
            }
            "GetBranch" => {
                let record = self.child(place, app_id, "branch", branch)?.1;
                Ok(json!({ "branch": view(&record) }))
            }
            "ListBranches" => {
                self.app(place, app_id)?;
                page(input, "branches", self.children(place, app_id, "branch"))
            }
            "UpdateBranch" => {
                check(b)?;
                let (key, mut record) = self.child(place, app_id, "branch", branch)?;
                copy(b, &mut record, &BRANCH_MEMBERS);
                record["updateTime"] = json!(now);
                self.put(place, &key, &record)?;
                Ok(json!({ "branch": view(&record) }))
            }
            "DeleteBranch" => {
                let (key, record) = self.child(place, app_id, "branch", branch)?;
                for hook in self.children(place, app_id, "webhook") {
                    if hook["branchName"] == branch {
                        let id = hook["webhookId"].as_str().unwrap_or_default();
                        let app_key = format!("{}/{app_id}", place.prefix);
                        self.records
                            .delete(&place.ctx.sandbox, &format!("{app_key}/webhook/{id}"));
                    }
                }
                self.records.delete(&place.ctx.sandbox, &key);
                Ok(json!({ "branch": view(&record) }))
            }
            "CreateBackendEnvironment" => {
                let name = required(b, "environmentName")?;
                let (app_key, _) = self.app(place, app_id)?;
                let key = format!("{app_key}/backend/{name}");
                if self.get(place, &key).is_some() {
                    return Err(invalid(format!(
                        "Backend environment {name} already exists."
                    )));
                }
                let mut record = json!({
                    "environmentName": name,
                    "backendEnvironmentArn":
                        format!("{}/{app_id}/backendenvironments/{name}", place.arn),
                    "createTime": now,
                    "updateTime": now,
                });
                copy(b, &mut record, &["stackName", "deploymentArtifacts"]);
                self.put(place, &key, &record)?;
                Ok(json!({ "backendEnvironment": record }))
            }
            "GetBackendEnvironment" => {
                let record = self.child(place, app_id, "backend", environment)?.1;
                Ok(json!({ "backendEnvironment": record }))
            }
            "ListBackendEnvironments" => {
                self.app(place, app_id)?;
                let mut items = self.children(place, app_id, "backend");
                if let Some(name) = b["environmentName"].as_str() {
                    items.retain(|e| e["environmentName"] == name);
                }
                page(input, "backendEnvironments", items)
            }
            "DeleteBackendEnvironment" => {
                let (key, record) = self.child(place, app_id, "backend", environment)?;
                self.records.delete(&place.ctx.sandbox, &key);
                Ok(json!({ "backendEnvironment": record }))
            }
            "CreateWebhook" => {
                let name = required(b, "branchName")?;
                let app_key = self.child(place, app_id, "branch", name)?.0;
                let id = self.host.ids.uuid().to_string();
                let record = json!({
                    "webhookId": id,
                    "webhookArn": format!("{}/{app_id}/webhooks/{id}", place.arn),
                    "webhookUrl": format!(
                        "{}/amplify-webhooks/{id}",
                        place.ctx.public_base_url.trim_end_matches('/')
                    ),
                    "appId": app_id,
                    "branchName": name,
                    "description": b["description"].as_str().unwrap_or_default(),
                    "createTime": now,
                    "updateTime": now,
                });
                let prefix = app_key.split("/branch/").next().unwrap_or(&app_key);
                self.put(place, &format!("{prefix}/webhook/{id}"), &record)?;
                Ok(json!({ "webhook": record }))
            }
            "GetWebhook" => Ok(json!({ "webhook": self.webhook(place, hook)?.1 })),
            "ListWebhooks" => {
                self.app(place, app_id)?;
                page(input, "webhooks", self.children(place, app_id, "webhook"))
            }
            "UpdateWebhook" => {
                let (key, mut record) = self.webhook(place, hook)?;
                if let Some(name) = b["branchName"].as_str() {
                    let app = record["appId"].as_str().unwrap_or_default().to_string();
                    self.child(place, &app, "branch", name)?;
                }
                copy(b, &mut record, &["branchName", "description"]);
                record["updateTime"] = json!(now);
                self.put(place, &key, &record)?;
                Ok(json!({ "webhook": record }))
            }
            "DeleteWebhook" => {
                let (key, record) = self.webhook(place, hook)?;
                self.records.delete(&place.ctx.sandbox, &key);
                Ok(json!({ "webhook": record }))
            }
            "ListTagsForResource" | "TagResource" | "UntagResource" => {
                let arn = input.param("resourceArn").unwrap_or_default();
                let (key, mut record) = self.tagged(place, arn)?;
                let mut tags: Map<String, Value> =
                    record["tags"].as_object().cloned().unwrap_or_default();
                if op == "ListTagsForResource" {
                    return Ok(json!({ "tags": tags }));
                }
                if op == "TagResource" {
                    let given = b["tags"]
                        .as_object()
                        .ok_or_else(|| invalid("tags is required"))?;
                    tags.extend(given.clone());
                } else {
                    for (_, k) in input.query.iter().filter(|(q, _)| q == "tagKeys") {
                        tags.remove(k);
                    }
                }
                record["tags"] = Value::Object(tags);
                self.put(place, &key, &record)?;
                Ok(json!({}))
            }
            other => Err(CloudError::not_implemented("amplify", other)),
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Amplify {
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
        if meta.name == "TriggerWebhook" {
            return Err(CloudError::new(
                ErrorKind::NotImplemented,
                "MCLE builds nothing, so this webhook starts no job".to_string(),
            ));
        }
        for member in ["iamServiceRoleArn", "computeRoleArn"] {
            if let Some(role) = input.body[member].as_str().filter(|r| !r.is_empty()) {
                targets::pass_role(&self.host, ctx, role, "amplify.amazonaws.com").await?;
            }
        }
        self.call(&Place::of(ctx), meta.name, &input)
            .map(OpOutput::json)
    }
}
