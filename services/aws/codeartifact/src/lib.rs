#![forbid(unsafe_code)]

//! CodeArtifact as a control plane: domains, repositories, their upstreams, external
//! connections, permissions policies and tags. There are no package endpoints.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const NO_PACKAGES: &str = "MCLE serves no package endpoints: CodeArtifact here only keeps domains \
                           and repositories";

const EXTERNAL: [(&str, &str); 9] = [
    ("public:npmjs", "npm"),
    ("public:pypi", "pypi"),
    ("public:maven-central", "maven"),
    ("public:maven-googleandroid", "maven"),
    ("public:maven-gradleplugins", "maven"),
    ("public:maven-commonsware", "maven"),
    ("public:nuget-org", "nuget"),
    ("public:ruby-gems-org", "ruby"),
    ("public:crates-io", "cargo"),
];

pub struct CodeArtifact {
    host: Host,
    /// Domains at `account/region/domain`, repositories at `account/region/domain/repository`.
    items: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CodeArtifact {
        host: host.clone(),
        items: Store::new(host.state.clone(), "codeartifact"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("ValidationException")
}

fn missing(message: impl Into<String>) -> CloudError {
    CloudError::not_found(message).with_code("ResourceNotFoundException")
}

fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message).with_code("ConflictException")
}

fn check_name<'a>(value: Option<&'a str>, what: &str, most: usize) -> Result<&'a str, CloudError> {
    value
        .filter(|n| {
            (2..=most).contains(&n.len())
                && n.starts_with(|c: char| c.is_ascii_alphanumeric())
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        })
        .ok_or_else(|| invalid(format!("Invalid {what}")))
}

fn add_tags(record: &mut Value, add: &Value) -> Result<(), CloudError> {
    let mut tags = record["tags"].as_array().cloned().unwrap_or_default();
    for t in add.as_array().into_iter().flatten() {
        let key = t["key"].as_str().unwrap_or_default();
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") {
            return Err(invalid("Invalid tag"));
        }
        tags.retain(|have| have["key"] != key);
        tags.push(t.clone());
    }
    if tags.len() > 200 {
        return Err(invalid("at most 200 tags"));
    }
    record["tags"] = json!(tags);
    Ok(())
}

/// A request member wherever the protocol puts it.
fn member(input: &OpInput, name: &str) -> Value {
    match input.query(name) {
        Some(v) => json!(v),
        None => input.body.get(name).cloned().unwrap_or(Value::Null),
    }
}

struct Req<'a> {
    ctx: &'a RequestContext,
    input: &'a OpInput,
    account: String,
    region: String,
}

impl Req<'_> {
    fn arn(&self, rest: &str) -> String {
        format!(
            "arn:aws:codeartifact:{}:{}:{rest}",
            self.region, self.account
        )
    }

    fn key(&self, rest: &str) -> String {
        format!("{}/{}/{rest}", self.account, self.region)
    }

    fn text(&self, name: &str) -> Option<String> {
        member(self.input, name).as_str().map(str::to_string)
    }

    fn domain_name(&self) -> Result<String, CloudError> {
        if let Some(owner) = self
            .text("domainOwner")
            .or_else(|| self.text("domain-owner"))
        {
            if owner != self.account {
                return Err(missing("MCLE does not serve another account's domain"));
            }
        }
        Ok(check_name(self.text("domain").as_deref(), "domain name", 50)?.to_string())
    }

    fn repository_name(&self) -> Result<String, CloudError> {
        Ok(check_name(self.text("repository").as_deref(), "repository name", 100)?.to_string())
    }

    fn page(&self, items: Vec<Value>, out: &str) -> Result<Value, CloudError> {
        let value = |n: &str, hyphen: &str| {
            let v = member(self.input, n);
            match v.is_null() {
                true => member(self.input, hyphen),
                false => v,
            }
        };
        let token = value("nextToken", "next-token");
        let from = match token.as_str() {
            None => 0,
            Some(t) => t
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= items.len())
                .ok_or_else(|| invalid("Invalid nextToken"))?,
        };
        let max = value("maxResults", "max-results");
        let size = max
            .as_u64()
            .or_else(|| max.as_str()?.parse().ok())
            .map_or(100, |n| (n as usize).clamp(1, 1000));
        let total = items.len();
        let mut result = json!({});
        result[out] = items.into_iter().skip(from).take(size).collect();
        if from + size < total {
            result["nextToken"] = json!((from + size).to_string());
        }
        Ok(result)
    }
}

impl CodeArtifact {
    fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp_nanos() as f64 / 1e9
    }

    fn get(&self, r: &Req, key: &str, what: &str) -> Result<Value, CloudError> {
        self.items
            .get(&r.ctx.sandbox, &r.key(key))
            .ok_or_else(|| missing(format!("{what} {key} does not exist")))
    }

    fn put(&self, r: &Req, key: &str, record: &Value) -> Result<(), CloudError> {
        self.items.put(&r.ctx.sandbox, &r.key(key), record)?;
        Ok(())
    }

    fn domain(&self, r: &Req) -> Result<(String, Value), CloudError> {
        let name = r.domain_name()?;
        let record = self.get(r, &name, "Domain")?;
        Ok((name, record))
    }

    /// The domain's repositories by name.
    fn repositories(&self, r: &Req, domain: &str) -> Vec<(String, Value)> {
        let prefix = r.key(&format!("{domain}/"));
        self.items
            .list(&r.ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, v)| (k[prefix.len()..].to_string(), v))
            .collect()
    }

    /// The domain or repository a policy operation is about.
    fn target(&self, r: &Req, repository: bool) -> Result<(String, Value), CloudError> {
        let (domain, record) = self.domain(r)?;
        if !repository {
            return Ok((domain, record));
        }
        let key = format!("{domain}/{}", r.repository_name()?);
        let record = self.get(r, &key, "Repository")?;
        Ok((key, record))
    }

    fn domain_json(&self, r: &Req, name: &str, d: &Value) -> Value {
        json!({
            "name": name,
            "owner": r.account,
            "arn": r.arn(&format!("domain/{name}")),
            "status": "Active",
            "createdTime": d["createdTime"],
            "encryptionKey": d["encryptionKey"],
            "repositoryCount": self.repositories(r, name).len(),
            "assetSizeBytes": 0,
        })
    }

    fn repository_json(r: &Req, domain: &str, name: &str, record: &Value) -> Value {
        json!({
            "name": name,
            "administratorAccount": r.account,
            "domainName": domain,
            "domainOwner": r.account,
            "arn": r.arn(&format!("repository/{domain}/{name}")),
            "description": record["description"],
            "upstreams": record["upstreams"],
            "externalConnections": record["externalConnections"],
            "createdTime": record["createdTime"],
        })
    }

    /// The upstreams a request names, each an existing repository of the domain.
    fn upstreams(&self, r: &Req, domain: &str, own: &str) -> Result<Option<Value>, CloudError> {
        let given = member(r.input, "upstreams");
        let Some(list) = given.as_array() else {
            return Ok(None);
        };
        if list.len() > 10 {
            return Err(CloudError::invalid("at most 10 upstream repositories")
                .with_code("ServiceQuotaExceededException")
                .with_status(402));
        }
        let mut out = Vec::new();
        for u in list {
            let name = u["repositoryName"].as_str().unwrap_or_default();
            if name == own {
                return Err(invalid("a repository cannot be its own upstream"));
            }
            self.get(r, &format!("{domain}/{name}"), "Repository")?;
            out.push(json!({ "repositoryName": name }));
        }
        Ok(Some(json!(out)))
    }

    /// The record a tagged ARN names.
    fn tagged(&self, r: &Req) -> Result<(String, Value), CloudError> {
        let arn = r
            .text("resourceArn")
            .ok_or_else(|| invalid("resourceArn is required"))?
            // A client that never learned its account leaves it out of the ARN.
            .replacen(
                &format!(":{}::", r.region),
                &format!(":{}:{}:", r.region, r.account),
                1,
            );
        let key = arn
            .strip_prefix(&r.arn("domain/"))
            .filter(|k| !k.contains('/'))
            .or_else(|| {
                arn.strip_prefix(&r.arn("repository/"))
                    .filter(|k| k.contains('/'))
            })
            .ok_or_else(|| missing(format!("No resource {arn}")))?
            .to_string();
        let record = self.get(r, &key, "Resource")?;
        Ok((key, record))
    }

    fn run(&self, r: &Req, op: &str) -> Result<Value, CloudError> {
        let sandbox = &r.ctx.sandbox;
        let body = &r.input.body;
        Ok(match op {
            "CreateDomain" => {
                let name = r.domain_name()?;
                if self.get(r, &name, "Domain").is_ok() {
                    return Err(conflict(format!("Domain {name} already exists")));
                }
                let key = body["encryptionKey"].as_str().map_or_else(
                    || {
                        format!(
                            "arn:aws:kms:{}:{}:alias/aws/codeartifact",
                            r.region, r.account
                        )
                    },
                    str::to_string,
                );
                let mut record = json!({ "createdTime": self.now(), "encryptionKey": key });
                add_tags(&mut record, &body["tags"])?;
                self.put(r, &name, &record)?;
                json!({ "domain": self.domain_json(r, &name, &record) })
            }
            "DescribeDomain" => {
                let (name, record) = self.domain(r)?;
                json!({ "domain": self.domain_json(r, &name, &record) })
            }
            "ListDomains" => {
                let prefix = r.key("");
                let domains = self
                    .items
                    .list(sandbox, &prefix)
                    .into_iter()
                    .filter(|(k, _)| !k[prefix.len()..].contains('/'))
                    .map(|(k, d)| {
                        let mut out = self.domain_json(r, &k[prefix.len()..], &d);
                        if let Some(o) = out.as_object_mut() {
                            o.remove("repositoryCount");
                            o.remove("assetSizeBytes");
                        }
                        out
                    })
                    .collect();
                r.page(domains, "domains")?
            }
            "DeleteDomain" => {
                let name = r.domain_name()?;
                let Ok(record) = self.get(r, &name, "Domain") else {
                    return Ok(json!({}));
                };
                if !self.repositories(r, &name).is_empty() {
                    return Err(conflict(format!("Domain {name} still has repositories")));
                }
                let mut out = self.domain_json(r, &name, &record);
                out["status"] = json!("Deleted");
                self.items.delete(sandbox, &r.key(&name));
                json!({ "domain": out })
            }
            "CreateRepository" => {
                let (domain, _) = self.domain(r)?;
                let name = r.repository_name()?;
                let key = format!("{domain}/{name}");
                if self.get(r, &key, "Repository").is_ok() {
                    return Err(conflict(format!("Repository {name} already exists")));
                }
                let mut record = json!({
                    "createdTime": self.now(),
                    "description": body["description"],
                    "upstreams": self.upstreams(r, &domain, &name)?.unwrap_or_else(|| json!([])),
                    "externalConnections": [],
                });
                add_tags(&mut record, &body["tags"])?;
                self.put(r, &key, &record)?;
                json!({ "repository": Self::repository_json(r, &domain, &name, &record) })
            }
            "DescribeRepository" | "UpdateRepository" => {
                let (domain, _) = self.domain(r)?;
                let name = r.repository_name()?;
                let key = format!("{domain}/{name}");
                let mut record = self.get(r, &key, "Repository")?;
                if op == "UpdateRepository" {
                    if !body["description"].is_null() {
                        record["description"] = body["description"].clone();
                    }
                    if let Some(u) = self.upstreams(r, &domain, &name)? {
                        record["upstreams"] = u;
                    }
                    self.put(r, &key, &record)?;
                }
                json!({ "repository": Self::repository_json(r, &domain, &name, &record) })
            }
            "DeleteRepository" => {
                let (domain, _) = self.domain(r)?;
                let name = r.repository_name()?;
                let key = format!("{domain}/{name}");
                let record = self.get(r, &key, "Repository")?;
                self.items.delete(sandbox, &r.key(&key));
                for (other, mut rec) in self.repositories(r, &domain) {
                    let left: Vec<Value> = rec["upstreams"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|u| u["repositoryName"] != name.as_str())
                        .cloned()
                        .collect();
                    rec["upstreams"] = json!(left);
                    self.put(r, &format!("{domain}/{other}"), &rec)?;
                }
                json!({ "repository": Self::repository_json(r, &domain, &name, &record) })
            }
            "ListRepositories" | "ListRepositoriesInDomain" => {
                let domains: Vec<String> = match op {
                    "ListRepositoriesInDomain" => vec![self.domain(r)?.0],
                    _ => self
                        .items
                        .list(sandbox, &r.key(""))
                        .into_iter()
                        .map(|(k, _)| k[r.key("").len()..].to_string())
                        .filter(|k| !k.contains('/'))
                        .collect(),
                };
                let wanted = r
                    .text("repository-prefix")
                    .or_else(|| r.text("repositoryPrefix"))
                    .unwrap_or_default();
                let mut out = Vec::new();
                for domain in domains {
                    for (name, record) in self.repositories(r, &domain) {
                        if !name.starts_with(&wanted) {
                            continue;
                        }
                        let mut o = Self::repository_json(r, &domain, &name, &record);
                        if let Some(o) = o.as_object_mut() {
                            o.remove("upstreams");
                            o.remove("externalConnections");
                        }
                        out.push(o);
                    }
                }
                r.page(out, "repositories")?
            }
            "AssociateExternalConnection" | "DisassociateExternalConnection" => {
                let (domain, _) = self.domain(r)?;
                let name = r.repository_name()?;
                let key = format!("{domain}/{name}");
                let mut record = self.get(r, &key, "Repository")?;
                let wanted = r
                    .text("external-connection")
                    .or_else(|| r.text("externalConnection"))
                    .ok_or_else(|| invalid("externalConnection is required"))?;
                let have = record["externalConnections"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let present = have
                    .iter()
                    .any(|c| c["externalConnectionName"] == wanted.as_str());
                if op == "AssociateExternalConnection" {
                    let format = EXTERNAL
                        .iter()
                        .find(|(n, _)| *n == wanted)
                        .map(|(_, f)| *f)
                        .ok_or_else(|| invalid(format!("Unknown connection {wanted}")))?;
                    if !present && !have.is_empty() {
                        return Err(CloudError::invalid(
                            "a repository has at most one external connection",
                        )
                        .with_code("ServiceQuotaExceededException")
                        .with_status(402));
                    }
                    record["externalConnections"] = json!([{
                        "externalConnectionName": wanted,
                        "packageFormat": format,
                        "status": "Available",
                    }]);
                } else {
                    if !present {
                        return Err(missing(format!("{wanted} is not connected")));
                    }
                    record["externalConnections"] = json!([]);
                }
                self.put(r, &key, &record)?;
                json!({ "repository": Self::repository_json(r, &domain, &name, &record) })
            }
            "PutDomainPermissionsPolicy"
            | "GetDomainPermissionsPolicy"
            | "DeleteDomainPermissionsPolicy"
            | "PutRepositoryPermissionsPolicy"
            | "GetRepositoryPermissionsPolicy"
            | "DeleteRepositoryPermissionsPolicy" => {
                let repository = op.contains("Repository");
                let (key, mut record) = self.target(r, repository)?;
                let arn = r.arn(&format!(
                    "{}/{key}",
                    if repository { "repository" } else { "domain" }
                ));
                let current = record["policy"].clone();
                let revision = r
                    .text("policy-revision")
                    .or_else(|| r.text("policyRevision"));
                if let Some(wanted) = &revision {
                    if current["revision"] != wanted.as_str() {
                        return Err(conflict("the policy revision has changed"));
                    }
                }
                let policy = if op.starts_with("Put") {
                    let document = body["policyDocument"].as_str().unwrap_or_default();
                    let parsed: Value = serde_json::from_str(document)
                        .map_err(|_| invalid("policyDocument is not JSON"))?;
                    if parsed.get("Statement").is_none() || document.len() > 7168 {
                        return Err(invalid("policyDocument is not a policy"));
                    }
                    let policy = json!({
                        "resourceArn": arn,
                        "revision": self.host.ids.uuid().simple().to_string(),
                        "document": document,
                    });
                    record["policy"] = policy.clone();
                    self.put(r, &key, &record)?;
                    policy
                } else {
                    if current.is_null() {
                        return Err(missing("there is no permissions policy"));
                    }
                    if op.starts_with("Delete") {
                        record["policy"] = Value::Null;
                        self.put(r, &key, &record)?;
                    }
                    current
                };
                json!({ "policy": policy })
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let (key, mut record) = self.tagged(r)?;
                match op {
                    "ListTagsForResource" => {
                        return Ok(json!({ "tags": record["tags"] }));
                    }
                    "TagResource" => add_tags(&mut record, &body["tags"])?,
                    _ => {
                        let keys = body["tagKeys"]
                            .as_array()
                            .ok_or_else(|| invalid("tagKeys is required"))?;
                        let left: Vec<Value> = record["tags"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|t| !keys.contains(&t["key"]))
                            .cloned()
                            .collect();
                        record["tags"] = json!(left);
                    }
                }
                self.put(r, &key, &record)?;
                json!({})
            }
            "ListPackages" => {
                self.target(r, true)?;
                json!({ "packages": [] })
            }
            "GetRepositoryEndpoint" | "GetAuthorizationToken" => {
                self.domain(r)?;
                return Err(invalid(NO_PACKAGES));
            }
            _ => return Err(CloudError::not_implemented(&r.ctx.service, &r.ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodeArtifact {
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
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let req = Req {
            ctx,
            input: &input,
            account,
            region,
        };
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(&req, meta.name).map(OpOutput::json)
    }
}
