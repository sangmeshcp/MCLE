#![forbid(unsafe_code)]

//! Cloud Map. Namespaces, services and instances live in the state store; a DNS namespace also
//! has a Route 53 hosted zone, which `dns.rs` keeps in step with the instances.

#[path = "../gen/mod.rs"]
pub mod gen;

mod dns;
mod instances;
mod namespaces;
mod services;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) type Tags = BTreeMap<String, String>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Record {
    /// As the Get operations report it.
    pub view: Value,
    #[serde(default)]
    pub tags: Tags,
}

pub struct CloudMap {
    host: Host,
    store: Store<Record>,
    /// Serializes changes, which also write Route 53 records.
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(CloudMap {
        host: host.clone(),
        store: Store::new(host.state.clone(), "servicediscovery"),
        lock: tokio::sync::Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("InvalidInput", message)
}

pub(crate) fn location(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

pub(crate) fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

pub(crate) fn arn(ctx: &RequestContext, resource: &str) -> String {
    let (account, region) = location(ctx);
    format!("arn:aws:servicediscovery:{region}:{account}:{resource}")
}

pub(crate) fn tags_of(v: &Value) -> Result<Tags, CloudError> {
    let mut out = Tags::new();
    for t in v.as_array().into_iter().flatten() {
        let key = text(&t["Key"]);
        let value = text(&t["Value"]);
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") || value.len() > 256 {
            return Err(invalid(
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        out.insert(key.into(), value.into());
    }
    match out.len() {
        0..=50 => Ok(out),
        _ => Err(error("TooManyTagsException", "at most 50 tags")),
    }
}

/// A page of `items`, sorted by key, as `{member: [...], NextToken}`.
pub(crate) fn listing(
    b: &Value,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match &b["MaxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("MaxResults must be between 1 and 100"))?,
    };
    let after = text(&b["NextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let page: Vec<(String, Value)> = rest.by_ref().take(size as usize).collect();
    let next = rest.next().and(page.last().map(|p| p.0.clone()));
    let mut out = Map::new();
    out.insert(member.into(), page.into_iter().map(|p| p.1).collect());
    if let Some(n) = next {
        out.insert("NextToken".into(), json!(n));
    }
    Ok(Value::Object(out))
}

/// Whether `value` passes a filter's condition on its values.
pub(crate) fn matches(filter: &Value, value: &str) -> Result<bool, CloudError> {
    let values: Vec<&str> = filter["Values"]
        .as_array()
        .into_iter()
        .flatten()
        .map(text)
        .collect();
    match filter["Condition"].as_str().unwrap_or("EQ") {
        "EQ" | "IN" => Ok(values.contains(&value)),
        "BEGINS_WITH" => Ok(values.iter().any(|v| value.starts_with(v))),
        other => Err(invalid(format!(
            "MCLE does not support the condition {other}"
        ))),
    }
}

impl CloudMap {
    pub(crate) fn now(&self) -> f64 {
        (self.host.clock.now().unix_timestamp_nanos() / 1_000_000) as f64 / 1000.0
    }

    /// The state key of `name` among the records of `kind` in the request's account and region.
    pub(crate) fn key(ctx: &RequestContext, kind: &str, name: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{kind}/{name}")
    }

    pub(crate) fn get(&self, ctx: &RequestContext, kind: &str, name: &str) -> Option<Record> {
        self.store.get(&ctx.sandbox, &Self::key(ctx, kind, name))
    }

    pub(crate) fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        name: &str,
        r: &Record,
    ) -> Result<(), CloudError> {
        self.store.put(&ctx.sandbox, &Self::key(ctx, kind, name), r)
    }

    pub(crate) fn delete(&self, ctx: &RequestContext, kind: &str, name: &str) {
        self.store.delete(&ctx.sandbox, &Self::key(ctx, kind, name));
    }

    pub(crate) fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<(String, Record)> {
        let prefix = Self::key(ctx, kind, "");
        self.store
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, r)| (k[prefix.len()..].to_string(), r))
            .collect()
    }

    /// Records a finished operation and answers with its ID.
    pub(crate) fn operation(
        &self,
        ctx: &RequestContext,
        kind: &str,
        targets: Value,
    ) -> Result<Value, CloudError> {
        let id = format!(
            "{}-{}",
            self.host.ids.alnum(32).to_lowercase(),
            self.host.ids.alnum(8).to_lowercase()
        );
        let now = self.now();
        let record = Record {
            view: json!({
                "Id": id, "OwnerAccount": location(ctx).0, "Type": kind, "Status": "SUCCESS",
                "CreateDate": now, "UpdateDate": now, "Targets": targets,
            }),
            tags: Tags::new(),
        };
        self.put(ctx, "operation", &id, &record)?;
        Ok(json!({ "OperationId": id }))
    }

    fn get_operation(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let id = text(&b["OperationId"]);
        let r = self
            .get(ctx, "operation", id)
            .ok_or_else(|| error("OperationNotFound", format!("operation {id} was not found")))?;
        Ok(json!({ "Operation": r.view }))
    }

    fn list_operations(&self, ctx: &RequestContext, b: &Value) -> Result<Value, CloudError> {
        let mut found = Vec::new();
        'next: for (id, r) in self.all(ctx, "operation") {
            let v = r.view;
            for f in b["Filters"].as_array().into_iter().flatten() {
                let value = match text(&f["Name"]) {
                    "NAMESPACE_ID" => text(&v["Targets"]["NAMESPACE"]),
                    "SERVICE_ID" => text(&v["Targets"]["SERVICE"]),
                    "STATUS" => text(&v["Status"]),
                    "TYPE" => text(&v["Type"]),
                    other => return Err(invalid(format!("MCLE does not filter by {other}"))),
                };
                if !matches(f, value)? {
                    continue 'next;
                }
            }
            found.push((id.clone(), json!({"Id": id, "Status": v["Status"]})));
        }
        listing(b, "Operations", found)
    }

    async fn tagging(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let wanted = text(&b["ResourceARN"]);
        let (kind, id, mut r) = ["namespace", "service"]
            .into_iter()
            .find_map(|kind| {
                self.all(ctx, kind)
                    .into_iter()
                    .find(|(_, r)| r.view["Arn"] == wanted)
                    .map(|(id, r)| (kind, id, r))
            })
            .ok_or_else(|| {
                error(
                    "ResourceNotFoundException",
                    format!("resource {wanted} was not found"),
                )
            })?;
        match op {
            "ListTagsForResource" => {
                let tags: Vec<Value> = r
                    .tags
                    .iter()
                    .map(|(k, v)| json!({"Key": k, "Value": v}))
                    .collect();
                return Ok(json!({ "Tags": tags }));
            }
            "TagResource" => {
                r.tags.extend(tags_of(&b["Tags"])?);
                if r.tags.len() > 50 {
                    return Err(error("TooManyTagsException", "at most 50 tags"));
                }
            }
            _ => {
                for k in b["TagKeys"].as_array().into_iter().flatten() {
                    r.tags.remove(text(k));
                }
            }
        }
        self.put(ctx, kind, &id, &r)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for CloudMap {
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
        let b = &input.body;
        let out = match meta.name {
            "CreateHttpNamespace" => self.create_namespace(ctx, b, "HTTP").await,
            "CreatePrivateDnsNamespace" => self.create_namespace(ctx, b, "DNS_PRIVATE").await,
            "CreatePublicDnsNamespace" => self.create_namespace(ctx, b, "DNS_PUBLIC").await,
            "GetNamespace" => self.get_namespace(ctx, b),
            "ListNamespaces" => self.list_namespaces(ctx, b),
            "UpdateHttpNamespace" => self.update_namespace(ctx, b, "HTTP").await,
            "UpdatePrivateDnsNamespace" => self.update_namespace(ctx, b, "DNS_PRIVATE").await,
            "UpdatePublicDnsNamespace" => self.update_namespace(ctx, b, "DNS_PUBLIC").await,
            "DeleteNamespace" => self.delete_namespace(ctx, b).await,
            "CreateService" => self.create_service(ctx, b).await,
            "GetService" => self.get_service(ctx, b),
            "ListServices" => self.list_services(ctx, b),
            "UpdateService" => self.update_service(ctx, b).await,
            "DeleteService" => self.delete_service(ctx, b).await,
            "RegisterInstance" => self.register(ctx, b).await,
            "DeregisterInstance" => self.deregister(ctx, b).await,
            "GetInstance" => self.get_instance(ctx, b),
            "ListInstances" => self.list_instances(ctx, b),
            "GetInstancesHealthStatus" => self.health_status(ctx, b),
            "UpdateInstanceCustomHealthStatus" => self.set_health(ctx, b).await,
            "DiscoverInstances" => self.discover(ctx, b),
            "DiscoverInstancesRevision" => self.discover_revision(ctx, b),
            "GetOperation" => self.get_operation(ctx, b),
            "ListOperations" => self.list_operations(ctx, b),
            name @ ("TagResource" | "UntagResource" | "ListTagsForResource") => {
                self.tagging(ctx, name, b).await
            }
            name => Err(CloudError::not_implemented("servicediscovery", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
