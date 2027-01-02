#![forbid(unsafe_code)]
//! Serverless Application Repository: the account's applications, their versions and templates,
//! and change sets that deploy them through CloudFormation.

#[path = "../gen/mod.rs"]
pub mod gen;
mod template;

use mcle_cloud_aws::targets::{self, As, Call};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const MAX_TEMPLATE: usize = 1024 * 1024;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let store = |ns| Store::new(host.state.clone(), ns);
    Arc::new(Repository {
        host: host.clone(),
        applications: store("serverlessrepo-applications"),
        versions: store("serverlessrepo-versions"),
        templates: store("serverlessrepo-templates"),
        documents: store("serverlessrepo-documents"),
        lock: Mutex::new(()),
    })
}

struct Repository {
    host: Host,
    applications: Store<Value>,
    versions: Store<Value>,
    templates: Store<Value>,
    /// Texts behind the links, kept in one place: they are fetched without credentials.
    documents: Store<Value>,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("BadRequestException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("NotFoundException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message.into()).with_code("ConflictException")
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

/// The parts that order two semantic versions; a pre-release comes before its release.
fn precedence(v: &str) -> (Vec<u64>, bool, String) {
    let v = v.split('+').next().unwrap_or(v);
    let (core, pre) = v.split_once('-').unwrap_or((v, ""));
    let numbers = core.split('.').filter_map(|n| n.parse().ok()).collect();
    (numbers, pre.is_empty(), pre.to_string())
}

fn semantic(v: &str) -> Result<&str, CloudError> {
    let core = v.split(['-', '+']).next().unwrap_or_default();
    let numbers: Vec<&str> = core.split('.').collect();
    let good = v.len() <= 100
        && numbers.len() == 3
        && numbers.iter().all(|n| n.parse::<u64>().is_ok())
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c));
    good.then_some(v)
        .ok_or_else(|| invalid(format!("{v} is not a semantic version")))
}

/// A page of `items`, in order; the token is how many came before.
fn page(input: &OpInput, member: &str, items: Vec<Value>) -> Result<Value, CloudError> {
    let size = match input.query("maxItems") {
        None => 100,
        Some(n) => n
            .parse()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("maxItems must be from 1 to 100"))?,
    };
    let start: usize = match input.query("nextToken") {
        None => 0,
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

/// The response members are camel-cased on the wire.
fn lower(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let mut chars = k.chars();
                    let first = chars.next().map(|c| c.to_ascii_lowercase());
                    (first.into_iter().chain(chars).collect(), lower(v))
                })
                .collect(),
        ),
        Value::Array(a) => a.iter().map(lower).collect(),
        other => other.clone(),
    }
}

impl Repository {
    fn now(&self) -> String {
        let now = self.host.clock.now();
        now.replace_nanosecond(0)
            .unwrap_or(now)
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    /// Stores `text` and returns the link to it.
    fn document(&self, ctx: &RequestContext, text: &str) -> Result<String, CloudError> {
        let id = self.host.ids.uuid().to_string();
        self.documents
            .put(&SandboxId::default(), &id, &json!(text))?;
        Ok(format!(
            "{}/sar-documents/{id}",
            ctx.public_base_url.trim_end_matches('/')
        ))
    }

    fn application(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        self.applications
            .get(&ctx.sandbox, id)
            .ok_or_else(|| missing(format!("Application {id} does not exist")))
    }

    /// The versions of an application, oldest in precedence first.
    fn versions_of(&self, ctx: &RequestContext, id: &str) -> Vec<Value> {
        let mut all: Vec<Value> = self
            .versions
            .list(&ctx.sandbox, &format!("{id}#"))
            .into_iter()
            .map(|(_, v)| v)
            .collect();
        all.sort_by_key(|v| precedence(v["SemanticVersion"].as_str().unwrap_or_default()));
        all
    }

    fn version(
        &self,
        ctx: &RequestContext,
        id: &str,
        wanted: Option<&str>,
    ) -> Result<Option<Value>, CloudError> {
        match wanted {
            None => Ok(self.versions_of(ctx, id).pop()),
            Some(v) => self
                .versions
                .get(&ctx.sandbox, &format!("{id}#{v}"))
                .map(Some)
                .ok_or_else(|| missing(format!("Version {v} does not exist"))),
        }
    }

    /// A version record from the members that describe it, not yet stored.
    fn new_version(
        &self,
        ctx: &RequestContext,
        id: &str,
        semantic_version: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        if !b["templateUrl"].is_null() {
            return Err(invalid("MCLE takes TemplateBody, not TemplateUrl"));
        }
        let body = required(b, "templateBody")?;
        if body.len() > MAX_TEMPLATE {
            return Err(invalid("The template is larger than 1 MB"));
        }
        let parsed = template::parse(body).map_err(invalid)?;
        let mut version = json!({
            "ApplicationId": id,
            "SemanticVersion": semantic(semantic_version)?,
            "CreationTime": self.now(),
            "ParameterDefinitions": template::parameters(&parsed),
            "RequiredCapabilities": template::capabilities(&parsed),
            "ResourcesSupported": true,
            "TemplateUrl": self.document(ctx, body)?,
            "_template": body,
        });
        for (from, to) in [
            ("sourceCodeUrl", "SourceCodeUrl"),
            ("sourceCodeArchiveUrl", "SourceCodeArchiveUrl"),
        ] {
            if let Some(v) = b[from].as_str() {
                version[to] = json!(v);
            }
        }
        Ok(version)
    }

    fn view(&self, application: &Value, version: Option<Value>) -> Value {
        let mut out = application.clone();
        if let Some(mut v) = version {
            if let Some(m) = v.as_object_mut() {
                m.remove("_template");
            }
            out["Version"] = v;
        }
        lower(&out)
    }

    fn create(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = required(b, "name")?;
        if name.len() > 140 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(invalid("Name holds letters, digits and hyphens, up to 140"));
        }
        let author = required(b, "author")?;
        let description = required(b, "description")?;
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        let id = format!("arn:aws:serverlessrepo:{region}:{account}:applications/{name}");
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        if self.applications.get(&ctx.sandbox, &id).is_some() {
            return Err(conflict(format!("Application {name} already exists")));
        }
        let mut application = json!({
            "ApplicationId": id,
            "Name": name,
            "Author": author,
            "Description": description,
            "CreationTime": self.now(),
            "Labels": b.get("labels").cloned().unwrap_or(json!([])),
            "IsVerifiedAuthor": false,
        });
        for (from, to) in [
            ("homePageUrl", "HomePageUrl"),
            ("spdxLicenseId", "SpdxLicenseId"),
            ("licenseUrl", "LicenseUrl"),
            ("readmeUrl", "ReadmeUrl"),
        ] {
            if let Some(v) = b[from].as_str() {
                application[to] = json!(v);
            }
        }
        for (from, to) in [("licenseBody", "LicenseUrl"), ("readmeBody", "ReadmeUrl")] {
            if let Some(text) = b[from].as_str() {
                application[to] = json!(self.document(ctx, text)?);
            }
        }
        let version = match b["semanticVersion"].as_str() {
            Some(v) => Some(self.new_version(ctx, &id, v, b)?),
            None => None,
        };
        if let Some(v) = &version {
            let key = format!("{id}#{}", v["SemanticVersion"].as_str().unwrap_or_default());
            self.versions.put(&ctx.sandbox, &key, v)?;
        }
        self.applications.put(&ctx.sandbox, &id, &application)?;
        Ok(self.view(&application, version))
    }

    fn create_version(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        id: &str,
    ) -> Result<Value, CloudError> {
        let wanted = input.param("SemanticVersion").unwrap_or_default();
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.application(ctx, id)?;
        let key = format!("{id}#{wanted}");
        if self.versions.get(&ctx.sandbox, &key).is_some() {
            return Err(conflict(format!("Version {wanted} already exists")));
        }
        let mut version = self.new_version(ctx, id, wanted, &input.body)?;
        self.versions.put(&ctx.sandbox, &key, &version)?;
        if let Some(m) = version.as_object_mut() {
            m.remove("_template");
        }
        Ok(lower(&version))
    }

    fn update(&self, ctx: &RequestContext, id: &str, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        let mut application = self.application(ctx, id)?;
        for (from, to) in [
            ("author", "Author"),
            ("description", "Description"),
            ("homePageUrl", "HomePageUrl"),
            ("labels", "Labels"),
            ("readmeUrl", "ReadmeUrl"),
        ] {
            if !b[from].is_null() {
                application[to] = b[from].clone();
            }
        }
        if let Some(text) = b["readmeBody"].as_str() {
            application["ReadmeUrl"] = json!(self.document(ctx, text)?);
        }
        self.applications.put(&ctx.sandbox, id, &application)?;
        Ok(self.view(&application, self.version(ctx, id, None)?))
    }

    fn template(&self, ctx: &RequestContext, id: &str, b: &Value) -> Result<Value, CloudError> {
        self.application(ctx, id)?;
        let version = self
            .version(ctx, id, b["semanticVersion"].as_str())?
            .ok_or_else(|| invalid("The application has no version"))?;
        let template_id = self.host.ids.uuid().to_string();
        let now = self.host.clock.now();
        let expires = (now + time::Duration::hours(1))
            .replace_nanosecond(0)
            .unwrap_or(now);
        let record = json!({
            "ApplicationId": id,
            "TemplateId": template_id,
            "SemanticVersion": version["SemanticVersion"],
            "TemplateUrl": version["TemplateUrl"],
            "CreationTime": self.now(),
            "ExpirationTime": expires.format(&Rfc3339).unwrap_or_default(),
        });
        self.templates
            .put(&ctx.sandbox, &format!("{id}#{template_id}"), &record)?;
        Ok(self.template_view(record))
    }

    fn template_view(&self, mut record: Value) -> Value {
        let expired = record["ExpirationTime"]
            .as_str()
            .and_then(|t| time::OffsetDateTime::parse(t, &Rfc3339).ok())
            .is_some_and(|t| t < self.host.clock.now());
        record["Status"] = json!(if expired { "EXPIRED" } else { "ACTIVE" });
        lower(&record)
    }

    /// Calls CloudFormation as the caller, returning the members of the result.
    async fn cloudformation(
        &self,
        ctx: &RequestContext,
        arn: &str,
        op: &str,
        body: Value,
    ) -> Result<Value, CloudError> {
        let who = As {
            sandbox: &ctx.sandbox,
            principal: ctx.principal.clone(),
            origin: targets::resource_id(arn),
            depth: 1,
        };
        let out =
            targets::invoke(&self.host, who, arn, Call::new("cloudformation", op, body)).await?;
        let bytes = targets::response_bytes(&out);
        let doc = match bytes.first() {
            Some(b'<') => mcle_cloud_aws::xml::parse(&bytes)
                .map_err(|e| CloudError::internal(format!("cloudformation answered {e}")))?,
            _ => targets::response_json(&out),
        };
        let response = &doc[format!("{op}Response")];
        let result = &response[format!("{op}Result")];
        Ok(if result.is_null() {
            doc
        } else {
            result.clone()
        })
    }

    async fn change_set(
        &self,
        ctx: &RequestContext,
        id: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        for member in ["notificationArns", "resourceTypes", "rollbackConfiguration"] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        self.application(ctx, id)?;
        let wanted = match b["templateId"].as_str() {
            Some(template_id) => Some(
                self.templates
                    .get(&ctx.sandbox, &format!("{id}#{template_id}"))
                    .ok_or_else(|| invalid(format!("Template {template_id} does not exist")))?
                    ["SemanticVersion"]
                    .clone(),
            ),
            None => None,
        };
        let version = self
            .version(
                ctx,
                id,
                b["semanticVersion"]
                    .as_str()
                    .or_else(|| wanted.as_ref().and_then(Value::as_str)),
            )?
            .ok_or_else(|| invalid("The application has no version"))?;
        let given: Vec<&str> = b["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let needed: Vec<&str> = version["RequiredCapabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            // Naming IAM resources covers creating them.
            .filter(|n| {
                !given.contains(n)
                    && !(*n == "CAPABILITY_IAM" && given.contains(&"CAPABILITY_NAMED_IAM"))
            })
            .collect();
        if !needed.is_empty() {
            return Err(invalid(format!(
                "Capabilities must acknowledge {}",
                needed.join(", ")
            )));
        }
        let stack = required(b, "stackName")?;
        let stack = match stack.strip_prefix("serverlessrepo-") {
            Some(_) => stack.to_string(),
            None => format!("serverlessrepo-{stack}"),
        };
        let existing = self
            .cloudformation(ctx, id, "DescribeStacks", json!({"StackName": stack}))
            .await;
        let create = match existing {
            Ok(found) => found.to_string().contains("REVIEW_IN_PROGRESS"),
            Err(e) if targets::error_text(&e).1.contains("does not exist") => true,
            Err(e) => return Err(e),
        };
        let semantic_version = version["SemanticVersion"].clone();
        let mut tags: Vec<Value> = b["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| json!({"Key": t["key"], "Value": t["value"]}))
            .collect();
        tags.push(json!({"Key": "serverlessrepo:applicationId", "Value": id}));
        tags.push(json!({"Key": "serverlessrepo:semanticVersion", "Value": semantic_version}));
        let parameters: Vec<Value> = b["parameterOverrides"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| json!({"ParameterKey": p["name"], "ParameterValue": p["value"]}))
            .collect();
        let name = b["changeSetName"]
            .as_str()
            .map_or_else(|| format!("a{}", self.host.ids.uuid()), str::to_string);
        let mut request = json!({
            "StackName": stack,
            "ChangeSetName": name,
            "ChangeSetType": if create { "CREATE" } else { "UPDATE" },
            "TemplateBody": version["_template"],
            "Parameters": parameters,
            "Capabilities": given,
            "Tags": tags,
        });
        if !b["description"].is_null() {
            request["Description"] = b["description"].clone();
        }
        let made = self
            .cloudformation(ctx, id, "CreateChangeSet", request)
            .await?;
        Ok(lower(&json!({
            "ApplicationId": id,
            "ChangeSetId": made["Id"],
            "StackId": made["StackId"],
            "SemanticVersion": semantic_version,
        })))
    }

    async fn call(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("ApplicationId").unwrap_or_default();
        let b = &input.body;
        let (status, out) = match op {
            "CreateApplication" => (201, self.create(ctx, b)?),
            "CreateApplicationVersion" => (201, self.create_version(ctx, input, id)?),
            "GetApplication" => {
                let application = self.application(ctx, id)?;
                let version = self.version(ctx, id, input.query("semanticVersion"))?;
                (200, self.view(&application, version))
            }
            "UpdateApplication" => (200, self.update(ctx, id, b)?),
            "DeleteApplication" => {
                let _guard = self.lock.lock().unwrap_or_else(|p| p.into_inner());
                self.application(ctx, id)?;
                for (key, _) in self.versions.list(&ctx.sandbox, &format!("{id}#")) {
                    self.versions.delete(&ctx.sandbox, &key);
                }
                for (key, _) in self.templates.list(&ctx.sandbox, &format!("{id}#")) {
                    self.templates.delete(&ctx.sandbox, &key);
                }
                self.applications.delete(&ctx.sandbox, id);
                return Ok(OpOutput::empty(204));
            }
            "ListApplications" => {
                let prefix = match &ctx.scope {
                    Scope::Aws { account, region } => {
                        format!("arn:aws:serverlessrepo:{region}:{account}:")
                    }
                    _ => String::new(),
                };
                let items = self
                    .applications
                    .list(&ctx.sandbox, &prefix)
                    .into_iter()
                    .map(|(_, mut a)| {
                        if let Some(m) = a.as_object_mut() {
                            for extra in ["IsVerifiedAuthor", "LicenseUrl", "ReadmeUrl"] {
                                m.remove(extra);
                            }
                        }
                        lower(&a)
                    })
                    .collect();
                (200, page(input, "applications", items)?)
            }
            "ListApplicationVersions" => {
                self.application(ctx, id)?;
                let items = self
                    .versions_of(ctx, id)
                    .into_iter()
                    .map(|v| {
                        let mut out = Map::new();
                        for k in [
                            "ApplicationId",
                            "SemanticVersion",
                            "CreationTime",
                            "SourceCodeUrl",
                        ] {
                            if !v[k].is_null() {
                                out.insert(k.into(), v[k].clone());
                            }
                        }
                        lower(&Value::Object(out))
                    })
                    .collect();
                (200, page(input, "versions", items)?)
            }
            "CreateCloudFormationTemplate" => (201, self.template(ctx, id, b)?),
            "GetCloudFormationTemplate" => {
                self.application(ctx, id)?;
                let template_id = input.param("TemplateId").unwrap_or_default();
                let record = self
                    .templates
                    .get(&ctx.sandbox, &format!("{id}#{template_id}"))
                    .ok_or_else(|| missing(format!("Template {template_id} does not exist")))?;
                (200, self.template_view(record))
            }
            "CreateCloudFormationChangeSet" => (201, self.change_set(ctx, id, b).await?),
            other => return Err(CloudError::not_implemented("serverlessrepo", other)),
        };
        Ok(OpOutput::json_status(status, out))
    }

    fn fetch(&self, input: &OpInput) -> OpOutput {
        let text = input
            .param("documentId")
            .and_then(|id| self.documents.get(&SandboxId::default(), id));
        let (status, data) = match text.as_ref().and_then(Value::as_str) {
            Some(text) => (200, text.to_string()),
            None => (404, "Not found".to_string()),
        };
        OpOutput {
            status,
            headers: vec![],
            body: Body::Text {
                content_type: "text/plain".into(),
                data,
            },
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Repository {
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
        match meta.name {
            "Document" => Ok(self.fetch(&input)),
            name => self.call(ctx, name, &input).await,
        }
    }
}
