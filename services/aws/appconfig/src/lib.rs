#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extensions;
mod validators;

use base64::Engine as _;
use bytes::Bytes;
use mcle_engine_config::{ConfigEngine, ConfigError, Precondition, Put, Selector};
use mcle_engine_crud::{CrudEngine, GenericCrudFacade, NoShaper};
use mcle_engine_secrets::SecretsEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use time::OffsetDateTime;

pub const APP: &str = "appconfig_application";
pub const ENV: &str = "appconfig_environment";
pub const PROFILE: &str = "appconfig_profile";
pub const STRATEGY: &str = "appconfig_strategy";
pub const DEPLOYMENT: &str = "appconfig_deployment";

/// Applications, environments, profiles, strategies and deployments are records in the CRUD
/// engine; hosted configuration versions are config-engine revisions. A deployment copies the
/// content it deploys, so the data plane (appconfigdata) reads only deployment records.
pub struct AppConfig {
    generic: GenericCrudFacade,
    versions: ConfigEngine,
    secrets: SecretsEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(AppConfig {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        versions: ConfigEngine::new(host),
        secrets: SecretsEngine::new(host),
        host: host.clone(),
    })
}

fn err(kind: ErrorKind, code: &str, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg).with_code(code)
}

fn bad(msg: impl Into<String>) -> CloudError {
    err(ErrorKind::InvalidArgument, "BadRequestException", msg)
}

fn missing(what: &str, id: &str) -> CloudError {
    err(
        ErrorKind::NotFound,
        "ResourceNotFoundException",
        format!("{what} {id} not found"),
    )
}

fn epoch(t: OffsetDateTime) -> Value {
    json!(t.unix_timestamp_nanos() as f64 / 1e9)
}

fn strip(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    v
}

/// Strategies every account has.
fn predefined() -> Vec<Value> {
    [
        ("AppConfig.AllAtOnce", 0, 10, 100.0, "LINEAR", "Quick"),
        (
            "AppConfig.Linear50PercentEvery30Seconds",
            1,
            1,
            50.0,
            "LINEAR",
            "Test/Demo",
        ),
        (
            "AppConfig.Canary10Percent20Minutes",
            20,
            10,
            10.0,
            "EXPONENTIAL",
            "AWS Recommended",
        ),
        (
            "AppConfig.Linear20PercentEvery6Minutes",
            30,
            30,
            20.0,
            "LINEAR",
            "AWS Recommended",
        ),
    ]
    .into_iter()
    .map(|(name, dur, bake, growth, ty, desc)| {
        json!({
            "Id": name, "Name": name, "Description": desc,
            "DeploymentDurationInMinutes": dur, "FinalBakeTimeInMinutes": bake,
            "GrowthFactor": growth, "GrowthType": ty, "ReplicateTo": "NONE",
        })
    })
    .collect()
}

pub fn scope(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

/// The record of `ty` under `parent` (`{account}/{region}[/...]`) whose id or name is `ident`.
pub fn resolve(
    crud: &CrudEngine,
    ctx: &RequestContext,
    ty: &str,
    parent: &str,
    ident: &str,
) -> Option<CrudRecord> {
    crud.get(&ctx.sandbox, ty, &format!("{parent}/{ident}"))
        .or_else(|| {
            crud.list(&ctx.sandbox, ty, parent)
                .into_iter()
                .find(|r| r.parent == parent && r.body["Name"] == ident)
        })
}

fn page(input: &OpInput, items: Vec<Value>) -> Result<Value, CloudError> {
    let max = match input.query("max_results") {
        Some(m) => m
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=50).contains(n))
            .ok_or_else(|| bad("MaxResults must be between 1 and 50."))?,
        None => 50,
    };
    let start = match input.query("next_token") {
        Some(t) => t
            .parse::<usize>()
            .map_err(|_| bad("The next token is invalid."))?,
        None => 0,
    };
    let end = (start + max).min(items.len());
    let mut out = json!({"Items": items.get(start..end).unwrap_or_default()});
    if end < items.len() {
        out["NextToken"] = json!(end.to_string());
    }
    Ok(out)
}

fn tags_in(body: &Value) -> Value {
    body.get("Tags")
        .filter(|t| t.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}))
}

impl AppConfig {
    fn crud(&self) -> &CrudEngine {
        self.generic.engine()
    }

    fn base(ctx: &RequestContext) -> String {
        let (a, r) = scope(ctx);
        format!("{a}/{r}")
    }

    fn new_id(&self) -> String {
        self.host.ids.hex(7)
    }

    fn create(
        &self,
        ctx: &RequestContext,
        ty: &str,
        parent: &str,
        id: &str,
        body: Value,
    ) -> Result<CrudRecord, CloudError> {
        let t = CrudTarget {
            id: format!("{parent}/{id}"),
            name: id.to_string(),
            parent: parent.to_string(),
        };
        self.crud()
            .create(&ctx.sandbox, ty, &t, body)?
            .ok_or_else(|| {
                err(
                    ErrorKind::Conflict,
                    "ConflictException",
                    format!("{id} already exists"),
                )
            })
    }

    /// `GetConfiguration`, the retired data plane: the latest completed deployment, with no
    /// content when the caller already has that version.
    fn configuration(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        if input.query("client_id").is_none_or(str::is_empty) {
            return Err(bad("ClientId is required."));
        }
        let named = |ty, parent: &str, param, what| {
            let ident = input.param(param).unwrap_or_default();
            resolve(self.crud(), ctx, ty, parent, ident).ok_or_else(|| missing(what, ident))
        };
        let app = named(APP, &Self::base(ctx), "Application", "Application")?;
        let env = named(ENV, &app.id, "Environment", "Environment")?;
        let profile = named(PROFILE, &app.id, "Configuration", "Configuration profile")?;
        let deployed = self
            .crud()
            .list(&ctx.sandbox, DEPLOYMENT, &env.id)
            .into_iter()
            .filter(|r| {
                r.parent == env.id
                    && r.body["ConfigurationProfileId"] == profile.body["Id"]
                    && r.body["State"] == "COMPLETE"
            })
            .max_by_key(|r| r.body["DeploymentNumber"].as_u64().unwrap_or(0))
            .ok_or_else(|| missing("Deployment", "of the configuration"))?;
        let text = |k: &str| deployed.body[k].as_str().unwrap_or_default();
        let version = text("ConfigurationVersion");
        let mut content_type = match text("_content_type") {
            "" => "application/octet-stream".to_string(),
            t => t.to_string(),
        };
        let mut data = Vec::new();
        if input.query("client_configuration_version") != Some(version) {
            data = base64::engine::general_purpose::STANDARD
                .decode(text("_content"))
                .unwrap_or_default();
            if profile.body["Type"] == "AWS.AppConfig.FeatureFlags" {
                data = mcle_cloud_aws::appconfig::flag_values(&data);
                content_type = "application/json".into();
            }
        }
        Ok(OpOutput {
            status: 200,
            headers: vec![("Configuration-Version".into(), version.to_string())],
            body: mcle_sdk::Body::Bytes {
                content_type,
                data: data.into(),
            },
        })
    }

    fn app(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let id = input.param("ApplicationId").unwrap_or_default();
        self.crud()
            .get(&ctx.sandbox, APP, &format!("{}/{id}", Self::base(ctx)))
            .ok_or_else(|| missing("Application", id))
    }

    fn child(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        ty: &str,
        param: &str,
        what: &str,
    ) -> Result<CrudRecord, CloudError> {
        let app = self.app(ctx, input)?;
        let id = input.param(param).unwrap_or_default();
        self.crud()
            .get(&ctx.sandbox, ty, &format!("{}/{id}", app.id))
            .ok_or_else(|| missing(what, id))
    }

    fn strategy(&self, ctx: &RequestContext, id: &str) -> Result<Value, CloudError> {
        if let Some(p) = predefined().into_iter().find(|s| s["Id"] == id) {
            return Ok(p);
        }
        resolve(self.crud(), ctx, STRATEGY, &Self::base(ctx), id)
            .map(|r| r.body)
            .ok_or_else(|| missing("Deployment strategy", id))
    }

    fn patch(
        &self,
        ctx: &RequestContext,
        rec: CrudRecord,
        input: &OpInput,
        fields: &[&str],
    ) -> Result<Value, CloudError> {
        let mut body = rec.body.clone();
        for f in fields {
            if let Some(v) = input.body.get(*f).filter(|v| !v.is_null()) {
                body[*f] = v.clone();
            }
        }
        Ok(strip(&self.crud().replace(&ctx.sandbox, rec, body)?.body))
    }

    fn content_key(ctx: &RequestContext, app: &str, profile: &str) -> String {
        format!("aws/{}|appconfig/{app}/{profile}", Self::base(ctx))
    }

    fn hosted_json(app: &str, profile: &str, r: &mcle_engine_config::Revision) -> Value {
        let mut v = json!({
            "ApplicationId": app,
            "ConfigurationProfileId": profile,
            "VersionNumber": r.version,
            "ContentType": r.content_type,
        });
        for k in ["Description", "VersionLabel"] {
            if let Some(x) = r.meta.get(k).filter(|x| x.is_string()) {
                v[k] = x.clone();
            }
        }
        v
    }

    fn hosted_output(
        app: &str,
        profile: &str,
        r: &mcle_engine_config::Revision,
        status: u16,
    ) -> OpOutput {
        let data = base64::engine::general_purpose::STANDARD
            .decode(&r.value)
            .unwrap_or_default();
        let ct = r
            .content_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".into());
        let mut out = OpOutput {
            status,
            headers: Vec::new(),
            body: Body::Bytes {
                content_type: ct.clone(),
                data: Bytes::from(data),
            },
        }
        .with_header("Application-Id", app)
        .with_header("Configuration-Profile-Id", profile)
        .with_header("Version-Number", r.version.to_string());
        for (k, h) in [
            ("Description", "Description"),
            ("VersionLabel", "VersionLabel"),
        ] {
            if let Some(x) = r.meta[k].as_str() {
                out = out.with_header(h, x);
            }
        }
        out
    }

    /// The content `profile` names at deployment: a hosted version, an SSM parameter or a secret.
    fn resolve_content(
        &self,
        ctx: &RequestContext,
        app: &str,
        profile: &Value,
        version: &str,
    ) -> Result<(String, String, Value), CloudError> {
        let uri = profile["LocationUri"].as_str().unwrap_or("hosted");
        if uri == "hosted" {
            let pid = profile["Id"].as_str().unwrap_or_default();
            let item = self
                .versions
                .get(&ctx.sandbox, &Self::content_key(ctx, app, pid))
                .ok_or_else(|| bad(format!("Configuration version {version} not found")))?;
            let r = version
                .parse::<u64>()
                .ok()
                .and_then(|n| item.find(Selector::Version(n)))
                .or_else(|| {
                    item.revisions
                        .iter()
                        .find(|r| r.meta["VersionLabel"] == version)
                })
                .ok_or_else(|| bad(format!("Configuration version {version} not found")))?;
            return Ok((
                r.value.clone(),
                r.content_type.clone().unwrap_or_default(),
                r.meta["VersionLabel"].clone(),
            ));
        }
        let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let (a, r) = scope(ctx);
        if let Some(name) = uri.strip_prefix("ssm-parameter://") {
            let key = format!("aws/{a}/{r}|{name}");
            let item = self
                .versions
                .get(&ctx.sandbox, &key)
                .filter(|i| i.live())
                .ok_or_else(|| bad(format!("Parameter {name} not found")))?;
            let rev = match version.parse::<u64>() {
                Ok(n) => item.find(Selector::Version(n)),
                Err(_) => item.current(),
            }
            .ok_or_else(|| bad(format!("Version {version} of parameter {name} not found")))?;
            return Ok((b64(&rev.value), "text/plain".into(), Value::Null));
        }
        if let Some(id) = uri.strip_prefix("secretsmanager://") {
            let s = self.secrets.get(&ctx.sandbox, &format!("{a}/{r}/{id}"));
            let v = s
                .find(mcle_engine_secrets::Selector::Label("AWSCURRENT"))
                .and_then(|v| v.payload.clone())
                .ok_or_else(|| bad(format!("Secret {id} not found")))?;
            let text = v["SecretString"].as_str().unwrap_or_default().to_string();
            return Ok((b64(&text), "text/plain".into(), Value::Null));
        }
        Err(bad(format!("Unsupported LocationUri {uri}")))
    }

    fn start_deployment(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        transformed: Option<String>,
    ) -> Result<OpOutput, CloudError> {
        let env = self.child(ctx, input, ENV, "EnvironmentId", "Environment")?;
        let app = self.app(ctx, input)?;
        let b = &input.body;
        let pid = b["ConfigurationProfileId"].as_str().unwrap_or_default();
        let profile = resolve(self.crud(), ctx, PROFILE, &app.id, pid)
            .ok_or_else(|| missing("Configuration profile", pid))?;
        let strategy =
            self.strategy(ctx, b["DeploymentStrategyId"].as_str().unwrap_or_default())?;
        let version = b["ConfigurationVersion"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let (content, content_type, label) =
            self.resolve_content(ctx, &app.name, &profile.body, &version)?;
        let content = transformed.unwrap_or(content);
        let n = self
            .crud()
            .list(&ctx.sandbox, DEPLOYMENT, &env.id)
            .into_iter()
            .filter(|r| r.parent == env.id)
            .count()
            + 1;
        let now = self.host.clock.now();
        let mut d = json!({
            "ApplicationId": app.name,
            "EnvironmentId": env.name,
            "DeploymentStrategyId": strategy["Id"],
            "ConfigurationProfileId": profile.name,
            "DeploymentNumber": n,
            "ConfigurationName": profile.body["Name"],
            "ConfigurationLocationUri": profile.body["LocationUri"],
            "ConfigurationVersion": version,
            "DeploymentDurationInMinutes": strategy["DeploymentDurationInMinutes"],
            "GrowthType": strategy["GrowthType"],
            "GrowthFactor": strategy["GrowthFactor"],
            "FinalBakeTimeInMinutes": strategy["FinalBakeTimeInMinutes"],
            "State": "COMPLETE",
            "PercentageComplete": 100.0,
            "StartedAt": epoch(now),
            "CompletedAt": epoch(now),
            "EventLog": [
                {"EventType": "DEPLOYMENT_COMPLETED", "TriggeredBy": "APPCONFIG", "Description": "Deployment completed", "OccurredAt": epoch(now)},
                {"EventType": "DEPLOYMENT_STARTED", "TriggeredBy": "USER", "Description": "Deployment started", "OccurredAt": epoch(now)},
            ],
            "_content": content,
            "_content_type": content_type,
            "_tags": tags_in(b),
        });
        if let Some(desc) = b.get("Description").filter(|x| x.is_string()) {
            d["Description"] = desc.clone();
        }
        if label.is_string() {
            d["VersionLabel"] = label;
        }
        let rec = self.create(ctx, DEPLOYMENT, &env.id, &n.to_string(), d)?;
        Ok(OpOutput::json_status(201, strip(&rec.body)))
    }

    fn tag_target(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        // A foreign ARN has no path, so it finds nothing below.
        let path = arn
            .splitn(6, ':')
            .nth(5)
            .filter(|_| !mcle_cloud_aws::foreign_arn(&ctx.scope, arn))
            .unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        let base = Self::base(ctx);
        let found = match parts.as_slice() {
            ["application", a] => self.crud().get(&ctx.sandbox, APP, &format!("{base}/{a}")),
            ["application", a, "environment", e] => {
                self.crud()
                    .get(&ctx.sandbox, ENV, &format!("{base}/{a}/{e}"))
            }
            ["application", a, "environment", e, "deployment", n] => {
                self.crud()
                    .get(&ctx.sandbox, DEPLOYMENT, &format!("{base}/{a}/{e}/{n}"))
            }
            ["application", a, "configurationprofile", p] => {
                self.crud()
                    .get(&ctx.sandbox, PROFILE, &format!("{base}/{a}/{p}"))
            }
            ["deploymentstrategy", s] => {
                self.crud()
                    .get(&ctx.sandbox, STRATEGY, &format!("{base}/{s}"))
            }
            _ => None,
        };
        found.ok_or_else(|| missing("Resource", arn))
    }

    fn op(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<OpOutput, CloudError> {
        let b = &input.body;
        let base = Self::base(ctx);
        let ok = |v: Value| Ok(OpOutput::json(v));
        let created = |rec: CrudRecord| Ok(OpOutput::json_status(201, strip(&rec.body)));
        let name = || -> Result<Value, CloudError> {
            b.get("Name")
                .filter(|n| n.as_str().is_some_and(|s| !s.is_empty()))
                .cloned()
                .ok_or_else(|| bad("Name is required."))
        };
        match op {
            "CreateApplication" => {
                let id = self.new_id();
                let mut body = json!({"Id": id, "Name": name()?, "_tags": tags_in(b)});
                if let Some(d) = b.get("Description") {
                    body["Description"] = d.clone();
                }
                created(self.create(ctx, APP, &base, &id, body)?)
            }
            "GetApplication" => ok(strip(&self.app(ctx, input)?.body)),
            "UpdateApplication" => {
                let rec = self.app(ctx, input)?;
                ok(self.patch(ctx, rec, input, &["Name", "Description"])?)
            }
            "DeleteApplication" => {
                let rec = self.app(ctx, input)?;
                for ty in [DEPLOYMENT, ENV, PROFILE] {
                    for r in self.crud().list(&ctx.sandbox, ty, &format!("{}/", rec.id)) {
                        self.crud().delete(&ctx.sandbox, ty, &r.id);
                    }
                }
                self.crud().delete(&ctx.sandbox, APP, &rec.id);
                Ok(OpOutput::empty(204))
            }
            "ListApplications" => {
                let items = self
                    .crud()
                    .list(&ctx.sandbox, APP, &base)
                    .into_iter()
                    .filter(|r| r.parent == base)
                    .map(|r| strip(&r.body))
                    .collect();
                ok(page(input, items)?)
            }
            "CreateEnvironment" => {
                let app = self.app(ctx, input)?;
                let id = self.new_id();
                let mut body = json!({
                    "ApplicationId": app.name, "Id": id, "Name": name()?,
                    "State": "READY_FOR_DEPLOYMENT",
                    "Monitors": b.get("Monitors").cloned().unwrap_or(json!([])),
                    "_tags": tags_in(b),
                });
                if let Some(d) = b.get("Description") {
                    body["Description"] = d.clone();
                }
                created(self.create(ctx, ENV, &app.id, &id, body)?)
            }
            "GetEnvironment" => ok(strip(
                &self
                    .child(ctx, input, ENV, "EnvironmentId", "Environment")?
                    .body,
            )),
            "UpdateEnvironment" => {
                let rec = self.child(ctx, input, ENV, "EnvironmentId", "Environment")?;
                ok(self.patch(ctx, rec, input, &["Name", "Description", "Monitors"])?)
            }
            "DeleteEnvironment" => {
                let rec = self.child(ctx, input, ENV, "EnvironmentId", "Environment")?;
                for r in self
                    .crud()
                    .list(&ctx.sandbox, DEPLOYMENT, &format!("{}/", rec.id))
                {
                    self.crud().delete(&ctx.sandbox, DEPLOYMENT, &r.id);
                }
                self.crud().delete(&ctx.sandbox, ENV, &rec.id);
                Ok(OpOutput::empty(204))
            }
            "ListEnvironments" => {
                let app = self.app(ctx, input)?;
                let items = self
                    .crud()
                    .list(&ctx.sandbox, ENV, &app.id)
                    .into_iter()
                    .filter(|r| r.parent == app.id)
                    .map(|r| strip(&r.body))
                    .collect();
                ok(page(input, items)?)
            }
            "CreateConfigurationProfile" => {
                let app = self.app(ctx, input)?;
                let uri = b["LocationUri"]
                    .as_str()
                    .ok_or_else(|| bad("LocationUri is required."))?;
                let ty = b["Type"].as_str().unwrap_or("AWS.Freeform");
                if !["AWS.Freeform", "AWS.AppConfig.FeatureFlags"].contains(&ty) {
                    return Err(bad(format!("Invalid configuration profile type {ty}")));
                }
                validators::check(&b["Validators"])?;
                if ty == "AWS.AppConfig.FeatureFlags" && uri != "hosted" {
                    return Err(bad(
                        "Feature flag configuration profiles must use hosted configuration.",
                    ));
                }
                let id = self.new_id();
                let mut body = json!({
                    "ApplicationId": app.name, "Id": id, "Name": name()?, "LocationUri": uri, "Type": ty,
                    "Validators": b.get("Validators").cloned().unwrap_or(json!([])),
                    "_tags": tags_in(b),
                });
                for k in ["Description", "RetrievalRoleArn", "KmsKeyIdentifier"] {
                    if let Some(v) = b.get(k).filter(|v| !v.is_null()) {
                        body[k] = v.clone();
                    }
                }
                created(self.create(ctx, PROFILE, &app.id, &id, body)?)
            }
            "GetConfigurationProfile" => ok(strip(
                &self
                    .child(
                        ctx,
                        input,
                        PROFILE,
                        "ConfigurationProfileId",
                        "Configuration profile",
                    )?
                    .body,
            )),
            "UpdateConfigurationProfile" => {
                let rec = self.child(
                    ctx,
                    input,
                    PROFILE,
                    "ConfigurationProfileId",
                    "Configuration profile",
                )?;
                validators::check(&input.body["Validators"])?;
                ok(self.patch(
                    ctx,
                    rec,
                    input,
                    &[
                        "Name",
                        "Description",
                        "RetrievalRoleArn",
                        "Validators",
                        "KmsKeyIdentifier",
                    ],
                )?)
            }
            "DeleteConfigurationProfile" => {
                let rec = self.child(
                    ctx,
                    input,
                    PROFILE,
                    "ConfigurationProfileId",
                    "Configuration profile",
                )?;
                let app = self.app(ctx, input)?;
                self.versions
                    .purge(&ctx.sandbox, &Self::content_key(ctx, &app.name, &rec.name));
                self.crud().delete(&ctx.sandbox, PROFILE, &rec.id);
                Ok(OpOutput::empty(204))
            }
            "ListConfigurationProfiles" => {
                let app = self.app(ctx, input)?;
                let ty = input.query("type");
                let items = self.crud().list(&ctx.sandbox, PROFILE, &app.id).into_iter()
                    .filter(|r| r.parent == app.id && ty.is_none_or(|t| r.body["Type"] == t))
                    .map(|r| {
                        let b = &r.body;
                        let types: Vec<Value> = b["Validators"].as_array().into_iter().flatten().map(|v| v["Type"].clone()).collect();
                        json!({"ApplicationId": b["ApplicationId"], "Id": b["Id"], "Name": b["Name"],
                               "LocationUri": b["LocationUri"], "ValidatorTypes": types, "Type": b["Type"]})
                    }).collect();
                ok(page(input, items)?)
            }
            "CreateHostedConfigurationVersion" => {
                let profile = self.child(
                    ctx,
                    input,
                    PROFILE,
                    "ConfigurationProfileId",
                    "Configuration profile",
                )?;
                let app = self.app(ctx, input)?;
                if profile.body["LocationUri"] != "hosted" {
                    return Err(bad(
                        "The configuration profile does not use hosted configuration.",
                    ));
                }
                let ct = input
                    .header("content-type")
                    .ok_or_else(|| bad("Content-Type is required."))?;
                if profile.body["Type"] == "AWS.AppConfig.FeatureFlags" {
                    let doc: Value = serde_json::from_slice(&input.raw)
                        .map_err(|_| bad("Feature flag configuration must be valid JSON."))?;
                    if !doc["flags"].is_object() || !doc["values"].is_object() {
                        return Err(bad(
                            "Feature flag configuration must have flags and values.",
                        ));
                    }
                }
                let key = Self::content_key(ctx, &app.name, &profile.name);
                let pre_latest = input
                    .header("latest-version-number")
                    .and_then(|v| v.parse::<u64>().ok());
                if let Some(latest) = pre_latest {
                    let cur = self.versions.get(&ctx.sandbox, &key).map_or(0, |i| i.next);
                    if cur != latest {
                        return Err(err(ErrorKind::Conflict, "ConflictException",
                            format!("Latest version number {latest} does not match the current latest version {cur}.")));
                    }
                }
                let mut meta = Map::new();
                if let Some(d) = input.header("description") {
                    meta.insert("Description".into(), json!(d));
                }
                if let Some(l) = input.header("versionlabel") {
                    let taken = self
                        .versions
                        .get(&ctx.sandbox, &key)
                        .is_some_and(|i| i.revisions.iter().any(|r| r.meta["VersionLabel"] == l));
                    if taken {
                        return Err(err(
                            ErrorKind::Conflict,
                            "ConflictException",
                            format!("Version label {l} is already in use."),
                        ));
                    }
                    meta.insert("VersionLabel".into(), json!(l));
                }
                let put = Put {
                    value: base64::engine::general_purpose::STANDARD.encode(&input.raw),
                    content_type: Some(ct.to_string()),
                    meta: Value::Object(meta),
                    ..Put::default()
                };
                let r = self
                    .versions
                    .put(&ctx.sandbox, &key, put, Precondition::Any, None)
                    .map_err(|e| match e {
                        ConfigError::Store(m) => CloudError::internal(m),
                        _ => bad("Could not create the version."),
                    })?;
                Ok(Self::hosted_output(&app.name, &profile.name, &r, 201))
            }
            "GetHostedConfigurationVersion" | "DeleteHostedConfigurationVersion" => {
                let profile = self.child(
                    ctx,
                    input,
                    PROFILE,
                    "ConfigurationProfileId",
                    "Configuration profile",
                )?;
                let app = self.app(ctx, input)?;
                let n: u64 = input
                    .param("VersionNumber")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let key = Self::content_key(ctx, &app.name, &profile.name);
                let item = self.versions.get(&ctx.sandbox, &key);
                let r = item
                    .as_ref()
                    .and_then(|i| i.find(Selector::Version(n)))
                    .cloned()
                    .ok_or_else(|| missing("Hosted configuration version", &n.to_string()))?;
                if op.starts_with("Get") {
                    return Ok(Self::hosted_output(&app.name, &profile.name, &r, 200));
                }
                self.versions
                    .drop_version(&ctx.sandbox, &key, n)
                    .map_err(|_| missing("Hosted configuration version", &n.to_string()))?;
                Ok(OpOutput::empty(204))
            }
            "ListHostedConfigurationVersions" => {
                let profile = self.child(
                    ctx,
                    input,
                    PROFILE,
                    "ConfigurationProfileId",
                    "Configuration profile",
                )?;
                let app = self.app(ctx, input)?;
                let label = input.query("version_label");
                let item = self
                    .versions
                    .get(
                        &ctx.sandbox,
                        &Self::content_key(ctx, &app.name, &profile.name),
                    )
                    .unwrap_or_default();
                let items = item
                    .revisions
                    .iter()
                    .rev()
                    .filter(|r| {
                        label.is_none_or(|l| {
                            mcle_engine_config::glob(
                                l,
                                r.meta["VersionLabel"].as_str().unwrap_or_default(),
                            )
                        })
                    })
                    .map(|r| Self::hosted_json(&app.name, &profile.name, r))
                    .collect();
                ok(page(input, items)?)
            }
            "CreateDeploymentStrategy" => {
                let id = self.new_id();
                let mut body = json!({
                    "Id": id, "Name": name()?,
                    "DeploymentDurationInMinutes": b["DeploymentDurationInMinutes"],
                    "GrowthFactor": b["GrowthFactor"],
                    "GrowthType": b.get("GrowthType").cloned().unwrap_or(json!("LINEAR")),
                    "FinalBakeTimeInMinutes": b.get("FinalBakeTimeInMinutes").cloned().unwrap_or(json!(0)),
                    "ReplicateTo": b.get("ReplicateTo").cloned().unwrap_or(json!("NONE")),
                    "_tags": tags_in(b),
                });
                if let Some(d) = b.get("Description") {
                    body["Description"] = d.clone();
                }
                created(self.create(ctx, STRATEGY, &base, &id, body)?)
            }
            "GetDeploymentStrategy" => ok(strip(
                &self.strategy(ctx, input.param("DeploymentStrategyId").unwrap_or_default())?,
            )),
            "UpdateDeploymentStrategy" | "DeleteDeploymentStrategy" => {
                let id = input.param("DeploymentStrategyId").unwrap_or_default();
                if id.starts_with("AppConfig.") {
                    return Err(bad("Predefined deployment strategies can't be changed."));
                }
                let rec = self
                    .crud()
                    .get(&ctx.sandbox, STRATEGY, &format!("{base}/{id}"))
                    .ok_or_else(|| missing("Deployment strategy", id))?;
                if op.starts_with("Delete") {
                    self.crud().delete(&ctx.sandbox, STRATEGY, &rec.id);
                    return Ok(OpOutput::empty(204));
                }
                ok(self.patch(
                    ctx,
                    rec,
                    input,
                    &[
                        "Description",
                        "DeploymentDurationInMinutes",
                        "FinalBakeTimeInMinutes",
                        "GrowthFactor",
                        "GrowthType",
                    ],
                )?)
            }
            "ListDeploymentStrategies" => {
                let mut items = predefined();
                items.extend(
                    self.crud()
                        .list(&ctx.sandbox, STRATEGY, &base)
                        .into_iter()
                        .filter(|r| r.parent == base)
                        .map(|r| strip(&r.body)),
                );
                ok(page(input, items)?)
            }
            "StartDeployment" => self.start_deployment(ctx, input, None),
            "GetConfiguration" => self.configuration(ctx, input),
            "CreateExtension"
            | "GetExtension"
            | "ListExtensions"
            | "UpdateExtension"
            | "DeleteExtension"
            | "CreateExtensionAssociation"
            | "GetExtensionAssociation"
            | "ListExtensionAssociations"
            | "UpdateExtensionAssociation"
            | "DeleteExtensionAssociation" => self.extension_op(ctx, op, input),
            "GetDeployment" | "StopDeployment" => {
                let env = self.child(ctx, input, ENV, "EnvironmentId", "Environment")?;
                let n = input.param("DeploymentNumber").unwrap_or_default();
                let rec = self
                    .crud()
                    .get(&ctx.sandbox, DEPLOYMENT, &format!("{}/{n}", env.id))
                    .ok_or_else(|| missing("Deployment", n))?;
                if op == "StopDeployment" && rec.body["State"] == "COMPLETE" {
                    return Err(bad("The deployment has already completed."));
                }
                ok(strip(&rec.body))
            }
            "ListDeployments" => {
                let env = self.child(ctx, input, ENV, "EnvironmentId", "Environment")?;
                let mut recs: Vec<CrudRecord> = self
                    .crud()
                    .list(&ctx.sandbox, DEPLOYMENT, &env.id)
                    .into_iter()
                    .filter(|r| r.parent == env.id)
                    .collect();
                recs.sort_by_key(|r| {
                    std::cmp::Reverse(r.body["DeploymentNumber"].as_u64().unwrap_or(0))
                });
                let items = recs
                    .iter()
                    .map(|r| {
                        let b = &r.body;
                        let mut s = json!({});
                        for k in [
                            "DeploymentNumber",
                            "ConfigurationName",
                            "ConfigurationVersion",
                            "DeploymentDurationInMinutes",
                            "GrowthType",
                            "GrowthFactor",
                            "FinalBakeTimeInMinutes",
                            "State",
                            "PercentageComplete",
                            "StartedAt",
                            "CompletedAt",
                            "VersionLabel",
                        ] {
                            if let Some(v) = b.get(k) {
                                s[k] = v.clone();
                            }
                        }
                        s
                    })
                    .collect();
                ok(page(input, items)?)
            }
            "ListTagsForResource" | "TagResource" | "UntagResource" => {
                let arn = input.param("ResourceArn").unwrap_or_default();
                let decoded = mcle_sdk::util::percent_decode(arn);
                if decoded.contains(":extension/") || decoded.contains(":extensionassociation/") {
                    return self.extension_tags(ctx, op, &decoded, input);
                }
                let rec = self.tag_target(ctx, arn)?;
                let mut tags = rec.body["_tags"].as_object().cloned().unwrap_or_default();
                match op {
                    "ListTagsForResource" => return ok(json!({"Tags": tags})),
                    "TagResource" => {
                        if let Some(t) = b["Tags"].as_object() {
                            tags.extend(t.clone());
                        }
                    }
                    _ => {
                        for (k, v) in &input.query {
                            if k == "tagKeys" {
                                tags.remove(v);
                            }
                        }
                    }
                }
                let mut body = rec.body.clone();
                body["_tags"] = Value::Object(tags);
                self.crud().replace(&ctx.sandbox, rec, body)?;
                Ok(OpOutput::empty(204))
            }
            _ => Err(err(
                ErrorKind::NotImplemented,
                "NotImplemented",
                format!("{op} is not implemented"),
            )),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl ServiceFacade for AppConfig {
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
        if meta.crud.is_some() {
            let _turn = turn();
            return self.generic.serve_now(ctx, meta, input);
        }
        match meta.name {
            "CreateHostedConfigurationVersion" => self.version_with_actions(ctx, input).await,
            "StartDeployment" => self.deploy_with_actions(ctx, input).await,
            "ValidateConfiguration" => self.validate_configuration(ctx, &input).await,
            "CreateExtension" | "UpdateExtension" => {
                self.check_extension_roles(ctx, &input.body["Actions"])
                    .await?;
                let _turn = turn();
                self.op(ctx, meta.name, &input)
            }
            _ => {
                let _turn = turn();
                self.op(ctx, meta.name, &input)
            }
        }
    }
}
