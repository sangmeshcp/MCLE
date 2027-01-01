#![forbid(unsafe_code)]
//! Amazon OpenSearch Service domains: configuration, access policies, tags and versions. With
//! a server backend (`--sidecars` or `MCLE_EXTERNAL_OPENSEARCH_URL`) each domain gets an
//! OpenSearch server, reached through the domain's endpoint (the `opensearchdata` service).

mod elasticsearch;
#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_aws::es::{self, DOMAIN};
use mcle_engine_crud::CrudEngine;
use mcle_engine_dbserver::{DbServers, Engine, Spec};
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, SandboxId, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

/// Prefix of the versions OpenSearch serves in place of Elasticsearch.
const ELASTICSEARCH: &str = "Elasticsearch_";
const DEFAULT_VERSION: &str = "OpenSearch_3.3";
const VERSIONS: [&str; 30] = [
    "OpenSearch_3.3",
    "OpenSearch_3.1",
    "OpenSearch_2.19",
    "OpenSearch_2.17",
    "OpenSearch_2.15",
    "OpenSearch_2.13",
    "OpenSearch_2.11",
    "OpenSearch_2.9",
    "OpenSearch_2.7",
    "OpenSearch_2.5",
    "OpenSearch_2.3",
    "OpenSearch_1.3",
    "OpenSearch_1.2",
    "OpenSearch_1.1",
    "OpenSearch_1.0",
    "Elasticsearch_7.10",
    "Elasticsearch_7.9",
    "Elasticsearch_7.8",
    "Elasticsearch_7.7",
    "Elasticsearch_7.4",
    "Elasticsearch_7.1",
    "Elasticsearch_6.8",
    "Elasticsearch_6.7",
    "Elasticsearch_6.5",
    "Elasticsearch_6.4",
    "Elasticsearch_6.3",
    "Elasticsearch_6.2",
    "Elasticsearch_6.0",
    "Elasticsearch_5.6",
    "Elasticsearch_5.5",
];
/// Settings a domain reports back, and `UpdateDomainConfig` changes.
const SETTINGS: [&str; 13] = [
    "ClusterConfig",
    "EBSOptions",
    "AccessPolicies",
    "IPAddressType",
    "SnapshotOptions",
    "VPCOptions",
    "CognitoOptions",
    "EncryptionAtRestOptions",
    "NodeToNodeEncryptionOptions",
    "AdvancedOptions",
    "LogPublishingOptions",
    "DomainEndpointOptions",
    "AdvancedSecurityOptions",
];
const MAX_TAGS: usize = 50;
/// The size AWS allows a domain access policy.
const MAX_POLICY: usize = 102_400;
/// Serialises changes to records, which the start of a server also writes. Shared because the
/// `es` service builds its own instance over the same records.
static CHANGES: Mutex<()> = Mutex::new(());

fn error(kind: ErrorKind, code: &str, status: u16, msg: impl Into<String>) -> CloudError {
    CloudError::new(kind, msg)
        .with_code(code)
        .with_status(status)
}

fn invalid(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::InvalidArgument, "ValidationException", 400, msg)
}

fn not_found(msg: impl Into<String>) -> CloudError {
    error(ErrorKind::NotFound, "ResourceNotFoundException", 409, msg)
}

fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

/// The server's version for an engine version MCLE has a server for.
fn server_version(engine_version: &str) -> Option<&str> {
    if let Some(v) = engine_version.strip_prefix(ELASTICSEARCH) {
        return Some(v);
    }
    engine_version
        .strip_prefix("OpenSearch_")
        .filter(|v| v.starts_with("2.") || v.starts_with("3."))
}

fn check_policy(policy: &str) -> Result<(), CloudError> {
    if policy.is_empty() {
        return Ok(());
    }
    let parsed = (policy.len() <= MAX_POLICY)
        .then(|| serde_json::from_str::<Value>(policy).ok())
        .flatten();
    match parsed.as_ref().and_then(|d| d.get("Statement")) {
        Some(Value::Array(_) | Value::Object(_)) => Ok(()),
        _ => Err(invalid(
            "Error setting policy: AccessPolicies is not valid.",
        )),
    }
}

/// A setting as stored: without the master password, which AWS never returns.
fn kept(name: &str, value: &Value) -> Value {
    let mut value = value.clone();
    if name == "AdvancedSecurityOptions" {
        if let Some(o) = value.as_object_mut() {
            o.remove("MasterUserOptions");
            o.remove("JWTOptions");
        }
    }
    value
}

fn defaults() -> Map<String, Value> {
    let Value::Object(o) = json!({
        "ClusterConfig": {
            "InstanceType": "r6g.large.search",
            "InstanceCount": 1,
            "DedicatedMasterEnabled": false,
            "ZoneAwarenessEnabled": false,
        },
        "EBSOptions": {"EBSEnabled": false},
        "AccessPolicies": "",
        "IPAddressType": "ipv4",
        "SnapshotOptions": {"AutomatedSnapshotStartHour": 0},
        "CognitoOptions": {"Enabled": false},
        "EncryptionAtRestOptions": {"Enabled": false},
        "NodeToNodeEncryptionOptions": {"Enabled": false},
        "AdvancedOptions": {"rest.action.multi.allow_explicit_index": "true"},
        "DomainEndpointOptions": {
            "EnforceHTTPS": false,
            "TLSSecurityPolicy": "Policy-Min-TLS-1-2-2019-07",
        },
        "AdvancedSecurityOptions": {"Enabled": false, "InternalUserDatabaseEnabled": false},
    }) else {
        unreachable!("an object literal")
    };
    o
}

/// The `DomainStatus` of a stored domain.
fn status(body: &Value) -> Value {
    let mut out = body.clone();
    if let Some(o) = out.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    let starting = body["_state"] == "starting";
    out["Processing"] = json!(starting);
    out["DomainProcessingStatus"] = json!(if starting { "Creating" } else { "Active" });
    if !starting {
        out["Endpoint"] = body["_endpoint"].clone();
    }
    out
}

/// The `DomainConfig` of a stored domain.
fn config(body: &Value) -> Value {
    let option = |value: Value| {
        json!({"Options": value, "Status": {
            "CreationDate": body["_created"],
            "UpdateDate": body["_updated"],
            "UpdateVersion": body["_revision"],
            "State": "Active",
            "PendingDeletion": false,
        }})
    };
    let mut out = Map::new();
    out.insert(
        "EngineVersion".into(),
        option(body["EngineVersion"].clone()),
    );
    for name in SETTINGS {
        if let Some(v) = body.get(name) {
            out.insert(name.into(), option(v.clone()));
        }
    }
    Value::Object(out)
}

struct Domains {
    host: Host,
    crud: CrudEngine,
}

pub struct OpenSearch(Arc<Domains>);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(OpenSearch(Arc::new(Domains {
        host: host.clone(),
        crud: CrudEngine::new(host),
    })))
}

impl Domains {
    fn lock(&self) -> MutexGuard<'_, ()> {
        CHANGES.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    fn id(ctx: &RequestContext, name: &str) -> String {
        let (account, region) = account_region(ctx);
        format!("{account}/{region}/{name}")
    }

    fn domain(&self, ctx: &RequestContext, name: &str) -> Result<CrudRecord, CloudError> {
        self.crud
            .get(&ctx.sandbox, DOMAIN, &Self::id(ctx, name))
            .ok_or_else(|| not_found(format!("Domain not found: {name}")))
    }

    fn domains(&self, ctx: &RequestContext) -> Vec<CrudRecord> {
        let (account, region) = account_region(ctx);
        let prefix = format!("{account}/{region}/");
        let mut all: Vec<CrudRecord> = self
            .crud
            .list(&ctx.sandbox, DOMAIN, "")
            .into_iter()
            .filter(|r| r.id.starts_with(&prefix))
            .collect();
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    fn by_arn(&self, ctx: &RequestContext, arn: &str) -> Result<CrudRecord, CloudError> {
        let name = arn.rsplit_once(":domain/").map_or("", |(_, n)| n);
        self.domain(ctx, name)
            .ok()
            .filter(|r| r.body["ARN"] == arn)
            .ok_or_else(|| not_found(format!("Domain not found: {arn}")))
    }

    fn change(&self, sb: &SandboxId, record: CrudRecord, body: Value) -> Result<(), CloudError> {
        self.crud.replace(sb, record, body)?;
        Ok(())
    }

    /// Starts the server of a domain in the background and records how that went.
    fn start(self: &Arc<Self>, sb: SandboxId, id: String, body: &Value) {
        let text = |k: &str| str_of(body, k).to_string();
        let (key, token, version) = (text("_server"), text("_token"), text("_version"));
        let elasticsearch = str_of(body, "EngineVersion").starts_with(ELASTICSEARCH);
        let domains = self.clone();
        tokio::spawn(async move {
            let servers = DbServers::of(&domains.host);
            // An external server holds one domain: its indices cannot be told apart.
            let started = if servers.claim(Engine::Opensearch, &format!("{}/{id}", sb.0)) {
                let mut spec = Spec::new(Engine::Opensearch).version(version);
                if elasticsearch {
                    spec = spec.elasticsearch();
                }
                servers.ensure(&key, &spec).await
            } else {
                Err(
                    "MCLE: the external OpenSearch server serves one domain, and another \
                     one has it"
                        .into(),
                )
            };
            let current = |d: &Domains| {
                d.crud
                    .get(&sb, DOMAIN, &id)
                    .filter(|r| r.body["_token"] == token.as_str())
            };
            {
                let _guard = domains.lock();
                let Some(record) = current(&domains) else {
                    drop(_guard);
                    servers.release(&key).await;
                    return;
                };
                let mut body = record.body.clone();
                match started {
                    Ok(Some(_)) => body["_state"] = json!("ready"),
                    Ok(None) => body["_state"] = json!("none"),
                    Err(e) => {
                        body["_state"] = json!("failed");
                        body["_error"] = json!(e);
                    }
                }
                // A failure to store it is a sandbox that is being dropped.
                let _ = domains.change(&sb, record, body);
            }
            let owner = domains.clone();
            servers.release_when(key.clone(), move || {
                owner
                    .crud
                    .get(&sb, DOMAIN, &id)
                    .is_some_and(|r| r.body["_token"] == token.as_str())
            });
        });
    }

    fn create(self: &Arc<Self>, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let name = str_of(b, "DomainName");
        let well_formed = (3..=28).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        if !well_formed {
            return Err(invalid(
                "DomainName must be 3 to 28 lowercase letters, numbers or hyphens, starting \
                 with a letter.",
            ));
        }
        let version = b
            .get("EngineVersion")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_VERSION);
        if !VERSIONS.contains(&version) {
            return Err(invalid(format!("Invalid engine version {version}.")));
        }
        check_policy(str_of(b, "AccessPolicies"))?;
        let tags = b.get("TagList").and_then(Value::as_array);
        if tags.is_some_and(|t| t.len() > MAX_TAGS) {
            return Err(invalid(format!("A domain holds at most {MAX_TAGS} tags.")));
        }
        let (account, region) = account_region(ctx);
        let servers = DbServers::of(&self.host);
        let active = servers.active(Engine::Opensearch);
        let suffix = self.host.ids.alnum(26).to_ascii_lowercase();
        let token = self.host.ids.alnum(12).to_ascii_lowercase();
        let now = self.now();
        let mut body = Value::Object(defaults());
        for setting in SETTINGS {
            if let Some(v) = b.get(setting).filter(|v| !v.is_null()) {
                let v = kept(setting, v);
                match (body[setting].as_object_mut(), v.as_object()) {
                    (Some(d), Some(v)) => d.extend(v.clone()),
                    _ => body[setting] = v,
                }
            }
        }
        for (k, v) in [
            ("DomainId", json!(format!("{account}/{name}"))),
            ("DomainName", json!(name)),
            (
                "ARN",
                json!(format!("arn:aws:es:{region}:{account}:domain/{name}")),
            ),
            ("EngineVersion", json!(version)),
            ("Created", json!(true)),
            ("Deleted", json!(false)),
            ("UpgradeProcessing", json!(false)),
            ("TagList", json!(tags.cloned().unwrap_or_default())),
            ("_created", json!(now)),
            ("_updated", json!(now)),
            ("_revision", json!(1)),
            ("_token", json!(token.clone())),
        ] {
            body[k] = v;
        }
        body["_endpoint"] = json!(if active {
            es::endpoint(&ctx.public_base_url, name, &suffix, &region)
        } else {
            format!("search-{name}-{suffix}.{region}.es.amazonaws.com")
        });
        let server = active.then(|| server_version(version)).flatten();
        match server {
            Some(v) => {
                body["_state"] = json!("starting");
                body["_version"] = json!(v);
                body["_server"] = json!(format!(
                    "{}/opensearch/{}/{token}",
                    ctx.sandbox.0,
                    Self::id(ctx, name)
                ));
            }
            None => {
                body["_state"] = json!("none");
                if active {
                    body["_error"] = json!(format!(
                        "MCLE: there is no server for {version}; use OpenSearch 2.x or 3.x"
                    ));
                }
            }
        }
        let target = CrudTarget {
            id: Self::id(ctx, name),
            name: name.to_string(),
            parent: format!("{account}/{region}"),
        };
        {
            let _guard = self.lock();
            if self
                .crud
                .create(&ctx.sandbox, DOMAIN, &target, body.clone())?
                .is_none()
            {
                return Err(error(
                    ErrorKind::AlreadyExists,
                    "ResourceAlreadyExistsException",
                    409,
                    format!("Domain {name} already exists."),
                ));
            }
        }
        if server.is_some() {
            self.start(ctx.sandbox.clone(), target.id, &body);
        }
        Ok(json!({"DomainStatus": status(&body)}))
    }

    fn update(&self, ctx: &RequestContext, name: &str, b: &Value) -> Result<Value, CloudError> {
        if let Some(p) = b.get("AccessPolicies").and_then(Value::as_str) {
            check_policy(p)?;
        }
        let dry = b.get("DryRun") == Some(&json!(true));
        let _guard = self.lock();
        let record = self.domain(ctx, name)?;
        let mut body = record.body.clone();
        for setting in SETTINGS {
            if let Some(v) = b.get(setting).filter(|v| !v.is_null()) {
                let v = kept(setting, v);
                match (body[setting].as_object_mut(), v.as_object()) {
                    (Some(d), Some(v)) => d.extend(v.clone()),
                    _ => body[setting] = v,
                }
            }
        }
        body["_updated"] = json!(self.now());
        body["_revision"] = json!(body["_revision"].as_u64().unwrap_or(1) + 1);
        let out = json!({"DomainConfig": config(&body)});
        if !dry {
            self.change(&ctx.sandbox, record, body)?;
        }
        Ok(out)
    }

    fn tags(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let arn = match op {
            "ListTags" => input.query("arn").unwrap_or_default(),
            _ => str_of(&input.body, "ARN"),
        };
        let _guard = self.lock();
        let record = self.by_arn(ctx, arn)?;
        let mut tags = record.body["TagList"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        match op {
            "ListTags" => return Ok(json!({"TagList": tags})),
            "AddTags" => {
                for tag in input.body["TagList"].as_array().into_iter().flatten() {
                    tags.retain(|t| t["Key"] != tag["Key"]);
                    tags.push(tag.clone());
                    if tags.len() > MAX_TAGS {
                        return Err(invalid(format!("A domain holds at most {MAX_TAGS} tags.")));
                    }
                }
            }
            _ => {
                let gone = input.body["TagKeys"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                tags.retain(|t| !gone.contains(&t["Key"]));
            }
        }
        let mut body = record.body.clone();
        body["TagList"] = json!(tags);
        self.change(&ctx.sandbox, record, body)?;
        Ok(json!({}))
    }

    async fn serve(
        self: &Arc<Self>,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let name = input.param("DomainName").unwrap_or_default();
        let b = &input.body;
        Ok(match op {
            "CreateDomain" => self.create(ctx, b)?,
            "DescribeDomain" => {
                json!({"DomainStatus": status(&self.domain(ctx, name)?.body)})
            }
            "DescribeDomains" => {
                let names: Vec<&str> = b["DomainNames"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let list: Vec<Value> = self
                    .domains(ctx)
                    .into_iter()
                    .filter(|r| names.contains(&str_of(&r.body, "DomainName")))
                    .map(|r| status(&r.body))
                    .collect();
                json!({"DomainStatusList": list})
            }
            "DescribeDomainConfig" => {
                json!({"DomainConfig": config(&self.domain(ctx, name)?.body)})
            }
            "UpdateDomainConfig" => self.update(ctx, name, b)?,
            "DeleteDomain" => {
                let record = {
                    let _guard = self.lock();
                    let record = self.domain(ctx, name)?;
                    self.crud.delete(&ctx.sandbox, DOMAIN, &record.id);
                    record
                };
                let key = str_of(&record.body, "_server");
                if !key.is_empty() {
                    DbServers::of(&self.host).release(key).await;
                }
                let mut gone = status(&record.body);
                gone["Deleted"] = json!(true);
                json!({"DomainStatus": gone})
            }
            "ListDomainNames" => {
                let engine = input.query("engineType");
                let names: Vec<Value> = self
                    .domains(ctx)
                    .into_iter()
                    .filter_map(|r| {
                        let version = str_of(&r.body, "EngineVersion");
                        let kind = version.split('_').next().unwrap_or_default();
                        engine.is_none_or(|e| e == kind).then(
                            || json!({"DomainName": r.body["DomainName"], "EngineType": kind}),
                        )
                    })
                    .collect();
                json!({"DomainNames": names})
            }
            "AddTags" | "RemoveTags" | "ListTags" => self.tags(ctx, op, input)?,
            "ListVersions" => json!({"Versions": VERSIONS}),
            "GetCompatibleVersions" => {
                // Upgrades within a major version; MCLE does not implement UpgradeDomain.
                let sources: Vec<String> = match input.query("domainName") {
                    Some(d) => vec![str_of(&self.domain(ctx, d)?.body, "EngineVersion").into()],
                    None => VERSIONS.iter().map(|v| v.to_string()).collect(),
                };
                let major = |v: &str| v.split('.').next().unwrap_or_default().to_string();
                let list: Vec<Value> = sources
                    .into_iter()
                    .map(|source| {
                        let at = VERSIONS.iter().position(|v| *v == source).unwrap_or(0);
                        let targets: Vec<&str> = VERSIONS[..at]
                            .iter()
                            .filter(|v| major(v) == major(&source))
                            .copied()
                            .collect();
                        json!({"SourceVersion": source, "TargetVersions": targets})
                    })
                    .collect();
                json!({"CompatibleVersions": list})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for OpenSearch {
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
        let name = elasticsearch::target(meta.name);
        let older = name != meta.name;
        let mut input = input;
        if older && matches!(name, "CreateDomain" | "UpdateDomainConfig") {
            input.body = elasticsearch::request(name, &input.body)?;
        }
        let out = self.0.serve(ctx, name, &input).await?;
        Ok(OpOutput::json(if older {
            elasticsearch::response(name, out)
        } else {
            out
        }))
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        let active = DbServers::of(&self.0.host).active(Engine::Opensearch);
        for sb in sandboxes {
            for record in self.0.crud.list(sb, DOMAIN, "") {
                if str_of(&record.body, "_server").is_empty() {
                    continue;
                }
                let id = record.id.clone();
                let mut body = record.body.clone();
                body["_state"] = json!(if active { "starting" } else { "none" });
                let _guard = self.0.lock();
                if self.0.change(sb, record, body.clone()).is_ok() && active {
                    self.0.start(sb.clone(), id, &body);
                }
            }
        }
    }
}
