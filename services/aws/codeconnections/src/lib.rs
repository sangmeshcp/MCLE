#![forbid(unsafe_code)]

//! CodeConnections as a control plane. Nothing here can complete a provider's handshake, so a
//! connection or host stays `PENDING`, as one made through the API does in AWS.

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, Route,
    RouteMatch, RouteTable, Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Value};
use std::sync::{Arc, LazyLock, Mutex};

const PROVIDERS: [&str; 7] = [
    "Bitbucket",
    "GitHub",
    "GitHubEnterpriseServer",
    "GitLab",
    "GitLabSelfManaged",
    "AzureDevOps",
    "GitHubEnterpriseCloudDataResidency",
];

/// The generated routes, and the targets the AWS CLI and boto3 send, which name the namespace too.
static ROUTES: LazyLock<RouteTable> = LazyLock::new(|| {
    let mut routes = gen::ROUTES.routes.to_vec();
    for r in gen::ROUTES.routes {
        if let RouteMatch::Target(t) = r.matcher {
            let full = format!("com.amazonaws.codeconnections.{t}");
            routes.push(Route {
                op: r.op,
                matcher: RouteMatch::Target(Box::leak(full.into_boxed_str())),
            });
        }
    }
    RouteTable {
        case_insensitive: gen::ROUTES.case_insensitive,
        routes: Box::leak(routes.into_boxed_slice()),
    }
});

pub struct CodeConnections {
    host: Host,
    /// Connections and hosts by ARN: `{"resource": …, "tags": […]}`.
    items: Store<Value>,
    lock: Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CodeConnections {
        host: host.clone(),
        items: Store::new(host.state.clone(), "codeconnections"),
        lock: Mutex::new(()),
    })
}

fn invalid(message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code("InvalidInputException")
}

fn missing(arn: &str) -> CloudError {
    CloudError::invalid(format!("Resource not found: {arn}")).with_code("ResourceNotFoundException")
}

fn name_of<'a>(body: &'a Value, member: &str, max: usize) -> Result<&'a str, CloudError> {
    body[member]
        .as_str()
        .filter(|n| {
            !n.is_empty()
                && n.len() <= max
                && n.chars()
                    .all(|c| c.is_alphanumeric() || " +-=._:/@".contains(c))
        })
        .ok_or_else(|| invalid(format!("Invalid {member}")))
}

fn provider(v: &Value) -> Result<&str, CloudError> {
    v.as_str().filter(|p| PROVIDERS.contains(p)).ok_or_else(|| {
        CloudError::invalid("Unsupported provider type")
            .with_code("UnsupportedProviderTypeException")
    })
}

fn endpoint(v: &Value) -> Result<&str, CloudError> {
    v.as_str()
        .filter(|e| (e.starts_with("https://") || e.starts_with("http://")) && e.len() <= 512)
        .ok_or_else(|| invalid("ProviderEndpoint must be a URL"))
}

/// Puts `add` into the `Key`/`Value` list `tags`.
fn merge_tags(tags: &mut Vec<Value>, add: &Value) -> Result<(), CloudError> {
    for t in add.as_array().into_iter().flatten() {
        let key = t["Key"].as_str().unwrap_or_default();
        let value = t["Value"].as_str().unwrap_or_default();
        if key.is_empty() || key.len() > 128 || value.len() > 256 || key.starts_with("aws:") {
            return Err(invalid("Invalid tag"));
        }
        tags.retain(|have| have["Key"] != key);
        tags.push(json!({ "Key": key, "Value": value }));
    }
    if tags.len() > 200 {
        return Err(CloudError::invalid("Too many tags").with_code("LimitExceededException"));
    }
    Ok(())
}

impl CodeConnections {
    fn get(&self, ctx: &RequestContext, body: &Value, member: &str) -> Result<Value, CloudError> {
        let arn = body[member]
            .as_str()
            .ok_or_else(|| invalid(format!("{member} is required")))?;
        self.items
            .get(&ctx.sandbox, arn)
            .ok_or_else(|| missing(arn))
    }

    /// Every resource of `kind` in the request's account and region.
    fn all(&self, ctx: &RequestContext, prefix: &str, kind: &str) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .items
            .list(&ctx.sandbox, prefix)
            .into_iter()
            .map(|(_, v)| v)
            .filter(|v| v["kind"] == kind)
            .collect();
        out.sort_by_key(|v| v["resource"]["Name"].to_string() + &v["arn"].to_string());
        out
    }

    fn page(items: Vec<Value>, body: &Value, member: &str) -> Result<Value, CloudError> {
        let from = match body["NextToken"].as_str() {
            None => 0,
            Some(t) => t
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= items.len())
                .ok_or_else(|| invalid("Invalid NextToken"))?,
        };
        let size = match body["MaxResults"].as_u64() {
            None | Some(0) => 50,
            Some(n) if n <= 100 => n as usize,
            Some(_) => return Err(invalid("MaxResults must be at most 100")),
        };
        let next = from + size;
        let total = items.len();
        let mut out = json!({});
        out[member] = items.into_iter().skip(from).take(size).collect();
        if next < total {
            out["NextToken"] = json!(next.to_string());
        }
        Ok(out)
    }

    fn create(
        &self,
        ctx: &RequestContext,
        kind: &str,
        arn: &str,
        resource: Value,
        tags: &Value,
    ) -> Result<Vec<Value>, CloudError> {
        let mut list = Vec::new();
        merge_tags(&mut list, tags)?;
        let record = json!({ "kind": kind, "arn": arn, "resource": resource, "tags": list });
        self.items.put(&ctx.sandbox, arn, &record)?;
        Ok(list)
    }

    fn run(&self, ctx: &RequestContext, op: &str, body: &Value) -> Result<Value, CloudError> {
        let (account, region) = match &ctx.scope {
            Scope::Aws { account, region } => (account.clone(), region.clone()),
            _ => ("000000000000".into(), "us-east-1".into()),
        };
        let prefix = format!("arn:aws:codeconnections:{region}:{account}:");
        Ok(match op {
            "CreateConnection" => {
                let name = name_of(body, "ConnectionName", 32)?;
                let (kind, host) = match body["HostArn"].as_str() {
                    Some(_) => {
                        if !body["ProviderType"].is_null() {
                            return Err(invalid("give ProviderType or HostArn, not both"));
                        }
                        let host = self.get(ctx, body, "HostArn")?;
                        (host["resource"]["ProviderType"].clone(), Some(host))
                    }
                    None => (json!(provider(&body["ProviderType"])?), None),
                };
                let arn = format!("{prefix}connection/{}", self.host.ids.uuid());
                let mut resource = json!({
                    "ConnectionName": name,
                    "ConnectionArn": arn,
                    "ProviderType": kind,
                    "OwnerAccountId": account,
                    "ConnectionStatus": "PENDING",
                });
                if let Some(host) = host {
                    resource["HostArn"] = host["arn"].clone();
                }
                let tags = self.create(ctx, "connection", &arn, resource, &body["Tags"])?;
                json!({ "ConnectionArn": arn, "Tags": tags })
            }
            "GetConnection" => {
                let c = self.get(ctx, body, "ConnectionArn")?;
                json!({ "Connection": c["resource"] })
            }
            "ListConnections" => {
                let items = self
                    .all(ctx, &prefix, "connection")
                    .into_iter()
                    .map(|v| v["resource"].clone())
                    .filter(|r| {
                        let wanted = |filter: &str, member: &str| {
                            body[filter].is_null() || body[filter] == r[member]
                        };
                        wanted("ProviderTypeFilter", "ProviderType")
                            && wanted("HostArnFilter", "HostArn")
                    })
                    .collect();
                Self::page(items, body, "Connections")?
            }
            "DeleteConnection" => {
                let c = self.get(ctx, body, "ConnectionArn")?;
                self.items
                    .delete(&ctx.sandbox, c["arn"].as_str().unwrap_or_default());
                json!({})
            }
            "CreateHost" => {
                let name = name_of(body, "Name", 64)?;
                if self
                    .all(ctx, &prefix, "host")
                    .iter()
                    .any(|h| h["resource"]["Name"] == name)
                {
                    return Err(CloudError::invalid(format!("Host {name} already exists"))
                        .with_code("ResourceUnavailableException"));
                }
                let id = self.host.ids.uuid().simple().to_string();
                let arn = format!("{prefix}host/{name}-{}", &id[..8]);
                let mut resource = json!({
                    "Name": name,
                    "ProviderType": provider(&body["ProviderType"])?,
                    "ProviderEndpoint": endpoint(&body["ProviderEndpoint"])?,
                    "Status": "PENDING",
                });
                if !body["VpcConfiguration"].is_null() {
                    resource["VpcConfiguration"] = body["VpcConfiguration"].clone();
                }
                let tags = self.create(ctx, "host", &arn, resource, &body["Tags"])?;
                json!({ "HostArn": arn, "Tags": tags })
            }
            "GetHost" => self.get(ctx, body, "HostArn")?["resource"].clone(),
            "ListHosts" => {
                let items = self
                    .all(ctx, &prefix, "host")
                    .into_iter()
                    .map(|v| {
                        let mut r = v["resource"].clone();
                        r["HostArn"] = v["arn"].clone();
                        r
                    })
                    .collect();
                Self::page(items, body, "Hosts")?
            }
            "UpdateHost" => {
                let mut h = self.get(ctx, body, "HostArn")?;
                if !body["ProviderEndpoint"].is_null() {
                    h["resource"]["ProviderEndpoint"] = json!(endpoint(&body["ProviderEndpoint"])?);
                }
                if !body["VpcConfiguration"].is_null() {
                    h["resource"]["VpcConfiguration"] = body["VpcConfiguration"].clone();
                }
                let arn = h["arn"].as_str().unwrap_or_default().to_string();
                self.items.put(&ctx.sandbox, &arn, &h)?;
                json!({})
            }
            "DeleteHost" => {
                let h = self.get(ctx, body, "HostArn")?;
                if self
                    .all(ctx, &prefix, "connection")
                    .iter()
                    .any(|c| c["resource"]["HostArn"] == h["arn"])
                {
                    return Err(CloudError::invalid("the host has connections")
                        .with_code("ResourceUnavailableException"));
                }
                self.items
                    .delete(&ctx.sandbox, h["arn"].as_str().unwrap_or_default());
                json!({})
            }
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                let mut r = self.get(ctx, body, "ResourceArn")?;
                let arn = r["arn"].as_str().unwrap_or_default().to_string();
                let mut tags = r["tags"].as_array().cloned().unwrap_or_default();
                match op {
                    "ListTagsForResource" => return Ok(json!({ "Tags": tags })),
                    "TagResource" => merge_tags(&mut tags, &body["Tags"])?,
                    _ => {
                        let keys = body["TagKeys"]
                            .as_array()
                            .ok_or_else(|| invalid("TagKeys is required"))?;
                        tags.retain(|t| !keys.contains(&t["Key"]));
                    }
                }
                r["tags"] = json!(tags);
                self.items.put(&ctx.sandbox, &arn, &r)?;
                json!({})
            }
            _ => return Err(CloudError::not_implemented(&ctx.service, &ctx.op)),
        })
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CodeConnections {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }

    fn routes(&self) -> &'static RouteTable {
        &ROUTES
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
        let _held = self.lock.lock().unwrap_or_else(|p| p.into_inner());
        self.run(ctx, meta.name, &input.body).map(OpOutput::json)
    }
}
