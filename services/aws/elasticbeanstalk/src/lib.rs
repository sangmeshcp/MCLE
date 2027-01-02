#![forbid(unsafe_code)]
//! Elastic Beanstalk: applications, versions, configuration templates and environments, as
//! records. Nothing is launched.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::{query, targets};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    SandboxId, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex};
use time::format_description::well_known::Rfc3339;

const XMLNS: &str = "http://elasticbeanstalk.amazonaws.com/docs/2010-12-01/";
const MAX_TAGS: usize = 50;

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Beanstalk {
        host: host.clone(),
        records: Store::new(host.state.clone(), "elasticbeanstalk"),
        lock: Mutex::new(()),
    })
}

struct Beanstalk {
    host: Host,
    /// Keys are `{account}/{region}/{kind}/…`; each record has its ARN in `_arn`.
    records: Store<Value>,
    lock: Mutex<()>,
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidParameterValue")
}

fn busy(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("OperationInProgressFailure")
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn truthy(v: &Value) -> bool {
    v == true || v == "true"
}

fn required<'a>(b: &'a Value, member: &str) -> Result<&'a str, CloudError> {
    b[member]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid(format!("{member} is required")))
}

/// A name that becomes part of a key and an ARN.
fn name<'a>(b: &'a Value, member: &str, longest: usize) -> Result<&'a str, CloudError> {
    let v = required(b, member)?;
    if v.chars().count() > longest || v.contains('/') {
        return Err(invalid(format!(
            "{member} holds up to {longest} characters and no /"
        )));
    }
    Ok(v)
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// The names asked for, or `None` for all.
fn asked<'a>(b: &'a Value, member: &str) -> Option<Vec<&'a str>> {
    let names: Vec<&str> = list(&b[member]).iter().map(text).collect();
    (!names.is_empty()).then_some(names)
}

fn view(record: &Value) -> Value {
    let mut out = record.clone();
    if let Some(m) = out.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    out
}

/// Applies `OptionSettings` and `OptionsToRemove`; one option is a resource, namespace and name.
fn options(current: &mut Vec<Value>, b: &Value) -> Result<(), CloudError> {
    let same = |a: &Value, b: &Value| {
        ["ResourceName", "Namespace", "OptionName"]
            .iter()
            .all(|m| text(&a[*m]) == text(&b[*m]))
    };
    for remove in list(&b["OptionsToRemove"]) {
        current.retain(|o| !same(o, remove));
    }
    for set in list(&b["OptionSettings"]) {
        required(set, "Namespace")?;
        required(set, "OptionName")?;
        current.retain(|o| !same(o, set));
        current.push(set.clone());
    }
    Ok(())
}

fn tags(given: &Value) -> Result<Map<String, Value>, CloudError> {
    let mut out = Map::new();
    for t in list(given) {
        let key = required(t, "Key")?;
        out.insert(key.into(), json!(text(&t["Value"])));
    }
    if out.len() > MAX_TAGS {
        return Err(
            CloudError::invalid("A resource takes up to 50 tags").with_code("TooManyTagsException")
        );
    }
    Ok(out)
}

struct Place {
    sb: SandboxId,
    prefix: String,
    arn: String,
}

impl Place {
    fn of(ctx: &RequestContext) -> Self {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.as_str(), region.as_str()),
            _ => ("000000000000", "us-east-1"),
        };
        Place {
            sb: ctx.sandbox.clone(),
            prefix: format!("{account}/{region}"),
            arn: format!("arn:aws:elasticbeanstalk:{region}:{account}"),
        }
    }

    fn app(&self, app: &str) -> String {
        format!("{}/application/{app}", self.prefix)
    }

    fn version(&self, app: &str, label: &str) -> String {
        format!("{}/version/{app}/{label}", self.prefix)
    }

    fn template(&self, app: &str, template: &str) -> String {
        format!("{}/template/{app}/{template}", self.prefix)
    }
}

impl Beanstalk {
    fn now(&self) -> String {
        let now = self.host.clock.now();
        now.replace_nanosecond(0)
            .unwrap_or(now)
            .format(&Rfc3339)
            .unwrap_or_default()
    }

    fn get(&self, p: &Place, key: &str) -> Option<Value> {
        self.records.get(&p.sb, key)
    }

    fn put(&self, p: &Place, key: &str, v: &Value) -> Result<(), CloudError> {
        self.records.put(&p.sb, key, v)
    }

    fn under(&self, p: &Place, kind: &str) -> Vec<(String, Value)> {
        self.records.list(&p.sb, &format!("{}/{kind}", p.prefix))
    }

    fn app(&self, p: &Place, app: &str) -> Result<Value, CloudError> {
        self.get(p, &p.app(app))
            .ok_or_else(|| invalid(format!("No Application named '{app}' found.")))
    }

    /// An application with the names of its versions and templates.
    fn application_view(&self, p: &Place, record: &Value) -> Value {
        let app = text(&record["ApplicationName"]);
        let names = |kind: &str, member: &str| -> Vec<Value> {
            self.under(p, &format!("{kind}/{app}/"))
                .into_iter()
                .map(|(_, v)| v[member].clone())
                .collect()
        };
        let mut out = view(record);
        out["Versions"] = json!(names("version", "VersionLabel"));
        out["ConfigurationTemplates"] = json!(names("template", "TemplateName"));
        out
    }

    /// Environments that are not terminated.
    fn running(&self, p: &Place) -> Vec<(String, Value)> {
        let mut all = self.under(p, "environment/");
        all.retain(|(_, e)| e["Status"] != "Terminated");
        all
    }

    /// The environment a request names by id or name.
    fn environment(&self, p: &Place, b: &Value) -> Result<(String, Value), CloudError> {
        let (id, env) = (b["EnvironmentId"].as_str(), b["EnvironmentName"].as_str());
        if id.is_none() && env.is_none() {
            return Err(invalid("EnvironmentId or EnvironmentName is required"));
        }
        self.running(p)
            .into_iter()
            .find(|(_, e)| {
                id.is_none_or(|i| e["EnvironmentId"] == i)
                    && env.is_none_or(|n| e["EnvironmentName"] == n)
            })
            .ok_or_else(|| {
                invalid(format!(
                    "No Environment found for {}.",
                    id.or(env).unwrap_or_default()
                ))
            })
    }

    /// What a template or environment runs on, from the request or the template it names.
    fn platform(
        &self,
        p: &Place,
        app: &str,
        b: &Value,
        out: &mut Value,
        settings: &mut Vec<Value>,
    ) -> Result<(), CloudError> {
        if let Some(template) = b["TemplateName"].as_str() {
            let t = self
                .get(p, &p.template(app, template))
                .ok_or_else(|| invalid(format!("Configuration Template {template} not found.")))?;
            for m in ["SolutionStackName", "PlatformArn"] {
                if !t[m].is_null() {
                    out[m] = t[m].clone();
                }
            }
            *settings = list(&t["_options"]).to_vec();
        }
        for m in ["SolutionStackName", "PlatformArn"] {
            if !b[m].is_null() {
                out[m] = b[m].clone();
            }
        }
        Ok(())
    }

    fn create_application(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let app = name(b, "ApplicationName", 100)?;
        if self.get(p, &p.app(app)).is_some() {
            return Err(invalid(format!("Application {app} already exists.")));
        }
        let now = self.now();
        let record = json!({
            "ApplicationName": app,
            "ApplicationArn": format!("{}:application/{app}", p.arn),
            "Description": b["Description"],
            "DateCreated": now,
            "DateUpdated": now,
            "_arn": format!("{}:application/{app}", p.arn),
            "_tags": tags(&b["Tags"])?,
        });
        self.put(p, &p.app(app), &record)?;
        Ok(record)
    }

    fn create_version(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let app = name(b, "ApplicationName", 100)?;
        let label = name(b, "VersionLabel", 100)?;
        for member in [
            "SourceBuildInformation",
            "BuildConfiguration",
            "ImageConfiguration",
        ] {
            if !b[member].is_null() {
                return Err(invalid(format!("MCLE does not support {member}")));
            }
        }
        if truthy(&b["Process"]) {
            return Err(invalid("MCLE does not process source bundles"));
        }
        if self.get(p, &p.app(app)).is_none() {
            if !truthy(&b["AutoCreateApplication"]) {
                self.app(p, app)?;
            }
            self.create_application(p, &json!({ "ApplicationName": app }))?;
        }
        let key = p.version(app, label);
        if self.get(p, &key).is_some() {
            return Err(invalid(format!(
                "Application Version {label} already exists."
            )));
        }
        let now = self.now();
        let arn = format!("{}:applicationversion/{app}/{label}", p.arn);
        let record = json!({
            "ApplicationName": app,
            "VersionLabel": label,
            "ApplicationVersionArn": arn,
            "Description": b["Description"],
            "SourceBundle": b["SourceBundle"],
            "Status": "Unprocessed",
            "DateCreated": now,
            "DateUpdated": now,
            "_arn": arn,
            "_tags": tags(&b["Tags"])?,
        });
        self.put(p, &key, &record)?;
        Ok(record)
    }

    fn create_template(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let app = name(b, "ApplicationName", 100)?;
        let template = name(b, "TemplateName", 100)?;
        self.app(p, app)?;
        let key = p.template(app, template);
        if self.get(p, &key).is_some() {
            return Err(invalid(format!(
                "Configuration Template {template} already exists."
            )));
        }
        let now = self.now();
        let mut record = json!({
            "ApplicationName": app,
            "TemplateName": template,
            "Description": b["Description"],
            "DateCreated": now,
            "DateUpdated": now,
            "_arn": format!("{}:configurationtemplate/{app}/{template}", p.arn),
            "_tags": tags(&b["Tags"])?,
        });
        let mut settings = Vec::new();
        let source = &b["SourceConfiguration"];
        if !source.is_null() {
            let from = json!({"TemplateName": required(source, "TemplateName")?});
            let from_app = source["ApplicationName"].as_str().unwrap_or(app);
            self.platform(p, from_app, &from, &mut record, &mut settings)?;
        }
        if !b["EnvironmentId"].is_null() {
            let (_, env) = self.environment(p, &json!({"EnvironmentId": b["EnvironmentId"]}))?;
            for m in ["SolutionStackName", "PlatformArn"] {
                record[m] = env[m].clone();
            }
            settings = list(&env["_options"]).to_vec();
        }
        let named = json!({
            "SolutionStackName": b["SolutionStackName"],
            "PlatformArn": b["PlatformArn"],
        });
        self.platform(p, app, &named, &mut record, &mut settings)?;
        if record["SolutionStackName"].is_null() && record["PlatformArn"].is_null() {
            return Err(invalid(
                "A SolutionStackName, PlatformArn or source configuration is required",
            ));
        }
        options(&mut settings, b)?;
        record["_options"] = json!(settings);
        self.put(p, &key, &record)?;
        Ok(settings_view(&record))
    }

    fn create_environment(&self, p: &Place, b: &Value) -> Result<Value, CloudError> {
        let app = name(b, "ApplicationName", 100)?;
        self.app(p, app)?;
        let env = name(b, "EnvironmentName", 40)?;
        if env.len() < 4 {
            return Err(invalid("EnvironmentName holds 4 to 40 characters"));
        }
        if self
            .running(p)
            .iter()
            .any(|(_, e)| e["EnvironmentName"] == env)
        {
            return Err(invalid(format!("Environment {env} already exists.")));
        }
        if !b["CNAMEPrefix"].is_null() {
            return Err(invalid(
                "MCLE serves no environment, so it takes no CNAMEPrefix",
            ));
        }
        if let Some(label) = b["VersionLabel"].as_str() {
            if self.get(p, &p.version(app, label)).is_none() {
                return Err(invalid(format!(
                    "No Application Version named '{label}' found."
                )));
            }
        }
        let id = format!(
            "e-{}",
            self.host
                .ids
                .pick_alphabet(10, b"abcdefghijklmnopqrstuvwxyz0123456789")
        );
        let now = self.now();
        let arn = format!("{}:environment/{app}/{env}", p.arn);
        let tier = match &b["Tier"] {
            Value::Null => json!({"Name": "WebServer", "Type": "Standard", "Version": "1.0"}),
            given => given.clone(),
        };
        let mut record = json!({
            "ApplicationName": app,
            "EnvironmentName": env,
            "EnvironmentId": id,
            "EnvironmentArn": arn,
            "Description": b["Description"],
            "VersionLabel": b["VersionLabel"],
            "TemplateName": b["TemplateName"],
            "OperationsRole": b["OperationsRole"],
            "Tier": tier,
            "Status": "Ready",
            "Health": "Grey",
            "HealthStatus": "NoData",
            "AbortableOperationInProgress": false,
            "DateCreated": now,
            "DateUpdated": now,
            "_arn": arn,
            "_tags": tags(&b["Tags"])?,
        });
        let mut settings = Vec::new();
        self.platform(p, app, b, &mut record, &mut settings)?;
        if record["SolutionStackName"].is_null() && record["PlatformArn"].is_null() {
            return Err(invalid(
                "A SolutionStackName, PlatformArn or TemplateName is required",
            ));
        }
        options(&mut settings, b)?;
        record["_options"] = json!(settings);
        self.put(p, &format!("{}/environment/{id}", p.prefix), &record)?;
        Ok(view(&record))
    }

    /// The record behind an ARN.
    fn tagged(&self, p: &Place, arn: &str) -> Result<(String, Value), CloudError> {
        self.records
            .list(&p.sb, &format!("{}/", p.prefix))
            .into_iter()
            .find(|(_, v)| v["_arn"] == arn && v["Status"] != "Terminated")
            .ok_or_else(|| {
                CloudError::invalid(format!("No resource found for {arn}"))
                    .with_code("ResourceNotFoundException")
            })
    }

    fn call(&self, p: &Place, op: &str, b: &Value) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let text_of = |m: &str| b[m].as_str().unwrap_or_default();
        let (app, label, template) = (
            text_of("ApplicationName"),
            text_of("VersionLabel"),
            text_of("TemplateName"),
        );
        Ok(match op {
            "CreateApplication" => {
                let record = self.create_application(p, b)?;
                json!({ "Application": self.application_view(p, &record) })
            }
            "DescribeApplications" => {
                let names = asked(b, "ApplicationNames");
                let found: Vec<Value> = self
                    .under(p, "application/")
                    .into_iter()
                    .filter(|(_, a)| {
                        names
                            .as_ref()
                            .is_none_or(|n| n.contains(&text(&a["ApplicationName"])))
                    })
                    .map(|(_, a)| self.application_view(p, &a))
                    .collect();
                json!({ "Applications": found })
            }
            "UpdateApplication" => {
                let mut record = self.app(p, app)?;
                record["Description"] = b["Description"].clone();
                record["DateUpdated"] = json!(self.now());
                self.put(p, &p.app(app), &record)?;
                json!({ "Application": self.application_view(p, &record) })
            }
            "DeleteApplication" => {
                let environments: Vec<(String, Value)> = self
                    .running(p)
                    .into_iter()
                    .filter(|(_, e)| e["ApplicationName"] == app)
                    .collect();
                if !environments.is_empty() && !truthy(&b["TerminateEnvByForce"]) {
                    return Err(busy(format!(
                        "Unable to delete application {app} because it has a running environment."
                    )));
                }
                for (key, mut e) in environments {
                    e["Status"] = json!("Terminated");
                    self.put(p, &key, &e)?;
                }
                for kind in ["version", "template"] {
                    for (key, _) in self.under(p, &format!("{kind}/{app}/")) {
                        self.records.delete(&p.sb, &key);
                    }
                }
                self.records.delete(&p.sb, &p.app(app));
                json!({})
            }
            "CreateApplicationVersion" => {
                json!({ "ApplicationVersion": view(&self.create_version(p, b)?) })
            }
            "DescribeApplicationVersions" => {
                let labels = asked(b, "VersionLabels");
                let found: Vec<Value> = self
                    .under(p, "version/")
                    .into_iter()
                    .filter(|(_, v)| {
                        (app.is_empty() || v["ApplicationName"] == app)
                            && labels
                                .as_ref()
                                .is_none_or(|l| l.contains(&text(&v["VersionLabel"])))
                    })
                    .map(|(_, v)| view(&v))
                    .collect();
                json!({ "ApplicationVersions": found })
            }
            "UpdateApplicationVersion" => {
                let key = p.version(app, label);
                let mut record = self.get(p, &key).ok_or_else(|| {
                    invalid(format!("No Application Version named '{label}' found."))
                })?;
                record["Description"] = b["Description"].clone();
                record["DateUpdated"] = json!(self.now());
                self.put(p, &key, &record)?;
                json!({ "ApplicationVersion": view(&record) })
            }
            "DeleteApplicationVersion" => {
                if truthy(&b["DeleteSourceBundle"]) {
                    return Err(invalid("MCLE does not delete source bundles"));
                }
                if self
                    .running(p)
                    .iter()
                    .any(|(_, e)| e["ApplicationName"] == app && e["VersionLabel"] == label)
                {
                    return Err(busy(format!(
                        "Version {label} is deployed to an environment."
                    )));
                }
                self.records.delete(&p.sb, &p.version(app, label));
                json!({})
            }
            "CreateConfigurationTemplate" => self.create_template(p, b)?,
            "UpdateConfigurationTemplate" => {
                let key = p.template(app, template);
                let mut record = self.get(p, &key).ok_or_else(|| {
                    invalid(format!("Configuration Template {template} not found."))
                })?;
                if !b["Description"].is_null() {
                    record["Description"] = b["Description"].clone();
                }
                let mut settings = list(&record["_options"]).to_vec();
                options(&mut settings, b)?;
                record["_options"] = json!(settings);
                record["DateUpdated"] = json!(self.now());
                self.put(p, &key, &record)?;
                settings_view(&record)
            }
            "DeleteConfigurationTemplate" => {
                self.records.delete(&p.sb, &p.template(app, template));
                json!({})
            }
            "DescribeConfigurationSettings" => {
                self.app(p, app)?;
                let record = if !template.is_empty() {
                    self.get(p, &p.template(app, template)).ok_or_else(|| {
                        invalid(format!("Configuration Template {template} not found."))
                    })?
                } else {
                    let env = json!({"EnvironmentName": required(b, "EnvironmentName")?});
                    let (_, mut record) = self.environment(p, &env)?;
                    record["DeploymentStatus"] = json!("deployed");
                    record
                };
                json!({ "ConfigurationSettings": [settings_view(&record)] })
            }
            // Changes apply at once, so no draft configuration is ever left to discard.
            "DeleteEnvironmentConfiguration" => {
                self.environment(p, b)?;
                json!({})
            }
            "CreateEnvironment" => self.create_environment(p, b)?,
            "DescribeEnvironments" => {
                let names = asked(b, "EnvironmentNames");
                let ids = asked(b, "EnvironmentIds");
                let deleted = !matches!(&b["IncludeDeleted"], v if v == "false" || v == false);
                let found: Vec<Value> = self
                    .under(p, "environment/")
                    .into_iter()
                    .filter(|(_, e)| {
                        (app.is_empty() || e["ApplicationName"] == app)
                            && (label.is_empty() || e["VersionLabel"] == label)
                            && (deleted || e["Status"] != "Terminated")
                            && names
                                .as_ref()
                                .is_none_or(|n| n.contains(&text(&e["EnvironmentName"])))
                            && ids
                                .as_ref()
                                .is_none_or(|n| n.contains(&text(&e["EnvironmentId"])))
                    })
                    .map(|(_, e)| view(&e))
                    .collect();
                json!({ "Environments": found })
            }
            "UpdateEnvironment" => {
                let (key, mut record) = self.environment(p, b)?;
                let app = text(&record["ApplicationName"]).to_string();
                if !label.is_empty() && self.get(p, &p.version(&app, label)).is_none() {
                    return Err(invalid(format!(
                        "No Application Version named '{label}' found."
                    )));
                }
                let mut settings = list(&record["_options"]).to_vec();
                if !template.is_empty() {
                    self.platform(p, &app, b, &mut record, &mut settings)?;
                }
                for m in [
                    "Description",
                    "VersionLabel",
                    "TemplateName",
                    "SolutionStackName",
                    "PlatformArn",
                    "Tier",
                ] {
                    if !b[m].is_null() {
                        record[m] = b[m].clone();
                    }
                }
                options(&mut settings, b)?;
                record["_options"] = json!(settings);
                record["DateUpdated"] = json!(self.now());
                self.put(p, &key, &record)?;
                view(&record)
            }
            "TerminateEnvironment" => {
                let (key, mut record) = self.environment(p, b)?;
                record["Status"] = json!("Terminated");
                record["DateUpdated"] = json!(self.now());
                self.put(p, &key, &record)?;
                view(&record)
            }
            "DescribeEnvironmentResources" => {
                let (_, record) = self.environment(p, b)?;
                json!({"EnvironmentResources": {
                    "EnvironmentName": record["EnvironmentName"],
                    "AutoScalingGroups": [], "Instances": [], "LaunchConfigurations": [],
                    "LaunchTemplates": [], "LoadBalancers": [], "Triggers": [], "Queues": [],
                }})
            }
            "DescribeEvents" => json!({ "Events": [] }),
            "ListTagsForResource" => {
                let arn = required(b, "ResourceArn")?;
                let (_, record) = self.tagged(p, arn)?;
                let tags: Vec<Value> = record["_tags"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                json!({"ResourceArn": arn, "ResourceTags": tags})
            }
            "UpdateTagsForResource" => {
                let (key, mut record) = self.tagged(p, required(b, "ResourceArn")?)?;
                let mut current = record["_tags"].as_object().cloned().unwrap_or_default();
                current.extend(tags(&b["TagsToAdd"])?);
                for k in list(&b["TagsToRemove"]) {
                    current.remove(text(k));
                }
                if current.len() > MAX_TAGS {
                    return Err(CloudError::invalid("A resource takes up to 50 tags")
                        .with_code("TooManyTagsException"));
                }
                record["_tags"] = Value::Object(current);
                self.put(p, &key, &record)?;
                json!({})
            }
            other => return Err(CloudError::not_implemented("elasticbeanstalk", other)),
        })
    }
}

/// A template or environment as configuration settings.
fn settings_view(record: &Value) -> Value {
    let mut out = json!({ "OptionSettings": record["_options"] });
    for m in [
        "SolutionStackName",
        "PlatformArn",
        "ApplicationName",
        "TemplateName",
        "Description",
        "EnvironmentName",
        "DeploymentStatus",
        "DateCreated",
        "DateUpdated",
    ] {
        if !record[m].is_null() {
            out[m] = record[m].clone();
        }
    }
    out
}

#[async_trait::async_trait]
impl ServiceFacade for Beanstalk {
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
        if let Some(role) = input.body["OperationsRole"].as_str() {
            targets::pass_role(&self.host, ctx, role, "elasticbeanstalk.amazonaws.com").await?;
        }
        let result = self.call(&Place::of(ctx), meta.name, &input.body)?;
        Ok(query::render(meta.name, XMLNS, &ctx.request_id, &result))
    }
}
