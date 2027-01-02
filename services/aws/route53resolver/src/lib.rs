#![forbid(unsafe_code)]

//! Route 53 Resolver and DNS Firewall configuration. Nothing resolves through it.

#[path = "../gen/mod.rs"]
pub mod gen;

mod endpoints;
mod firewall;
mod querylog;
mod rules;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;

pub(crate) type Tags = BTreeMap<String, String>;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Record {
    /// As the Get operations report it.
    pub view: Value,
    #[serde(default)]
    pub tags: Tags,
    /// What belongs to the record and is read by other operations.
    #[serde(default)]
    pub extra: Value,
}

pub struct Resolver {
    host: Host,
    store: Store<Record>,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Resolver {
        host: host.clone(),
        store: Store::new(host.state.clone(), "route53resolver"),
        lock: tokio::sync::Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("InvalidParameterException", message)
}

pub(crate) fn missing(what: &str, id: &str) -> CloudError {
    error(
        "ResourceNotFoundException",
        format!("{what} with ID '{id}' does not exist."),
    )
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
        0..=200 => Ok(out),
        _ => Err(error("LimitExceededException", "at most 200 tags")),
    }
}

/// An optional resource name.
pub(crate) fn name_of(v: &Value) -> Result<Option<&str>, CloudError> {
    let Some(name) = v.as_str() else {
        return Ok(None);
    };
    let ok = name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_ ".contains(c))
        && (name.is_empty() || !name.chars().all(|c| c.is_ascii_digit()));
    match ok {
        true => Ok(Some(name)),
        false => Err(invalid(format!("{name:?} is not a valid name"))),
    }
}

/// A filter name and a member name, compared without case or underscores.
fn plain(name: &str) -> String {
    name.replace('_', "").to_ascii_lowercase()
}

/// A page of `items`, sorted by key, after the request's token.
pub(crate) fn page<T>(b: &Value, items: Vec<(String, T)>) -> Result<(Vec<T>, Value), CloudError> {
    let size = match &b["MaxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| invalid("MaxResults must be between 1 and 100"))?,
    };
    let after = text(&b["NextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size as usize) {
        last = Some(k);
        out.push(v);
    }
    let next = match rest.next() {
        Some(_) => json!(last),
        None => Value::Null,
    };
    Ok((out, next))
}

/// `{member: [...], NextToken, MaxResults}` of the views that pass the request's filters.
pub(crate) fn listing(
    b: &Value,
    member: &str,
    items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let mut items = items;
    for f in b["Filters"].as_array().into_iter().flatten() {
        let name = plain(text(&f["Name"]));
        let values: Vec<&str> = f["Values"]
            .as_array()
            .into_iter()
            .flatten()
            .map(text)
            .collect();
        let found = |v: &Value| match v {
            Value::String(s) => values
                .iter()
                .any(|x| s == x || name == "domainname" && s.trim_end_matches('.') == *x),
            Value::Number(n) => values.contains(&n.to_string().as_str()),
            Value::Array(a) => a.iter().any(|s| values.contains(&text(s))),
            _ => false,
        };
        let member_of = |v: &Value| {
            v.as_object()
                .and_then(|o| o.iter().find(|(k, _)| plain(k) == name))
                .map(|(_, v)| v.clone())
        };
        if items.first().is_some_and(|(_, v)| member_of(v).is_none())
            && !items.iter().any(|(_, v)| member_of(v).is_some())
        {
            return Err(invalid(format!("{} is not a filter", text(&f["Name"]))));
        }
        items.retain(|(_, v)| member_of(v).is_some_and(|m| found(&m)));
    }
    let size = b["MaxResults"].as_u64().unwrap_or(100);
    let (page, next) = page(b, items)?;
    let mut out = Map::new();
    out.insert(member.into(), Value::Array(page));
    out.insert("MaxResults".into(), json!(size));
    if !next.is_null() {
        out.insert("NextToken".into(), next);
    }
    Ok(Value::Object(out))
}

impl Resolver {
    pub(crate) fn now(&self) -> String {
        self.host.clock.now().format(&Rfc3339).unwrap_or_default()
    }

    pub(crate) fn id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.host.ids.alnum(16).to_lowercase())
    }

    pub(crate) fn arn(ctx: &RequestContext, resource: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:route53resolver:{region}:{account}:{resource}")
    }

    fn key(ctx: &RequestContext, kind: &str, name: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{kind}/{name}")
    }

    pub(crate) fn get(&self, ctx: &RequestContext, kind: &str, name: &str) -> Option<Record> {
        self.store.get(&ctx.sandbox, &Self::key(ctx, kind, name))
    }

    /// The record of `kind` that `id` names.
    pub(crate) fn need(
        &self,
        ctx: &RequestContext,
        kind: &str,
        what: &str,
        id: &Value,
    ) -> Result<Record, CloudError> {
        let id = text(id);
        self.get(ctx, kind, id).ok_or_else(|| missing(what, id))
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

    pub(crate) fn views(&self, ctx: &RequestContext, kind: &str) -> Vec<(String, Value)> {
        self.all(ctx, kind)
            .into_iter()
            .map(|(k, r)| (k, r.view))
            .collect()
    }

    /// Fails when a record of `kind` was made by the same request.
    pub(crate) fn first_use(
        &self,
        ctx: &RequestContext,
        kind: &str,
        b: &Value,
    ) -> Result<String, CloudError> {
        let request = text(&b["CreatorRequestId"]);
        if request.is_empty() || request.len() > 255 {
            return Err(invalid("CreatorRequestId is 1 to 255 characters"));
        }
        match self
            .all(ctx, kind)
            .iter()
            .any(|(_, r)| r.view["CreatorRequestId"] == request)
        {
            true => Err(error(
                "ResourceExistsException",
                format!("a resource was already created with CreatorRequestId {request}"),
            )),
            false => Ok(request.to_string()),
        }
    }

    async fn tagging(
        &self,
        ctx: &RequestContext,
        op: &str,
        b: &Value,
    ) -> Result<Value, CloudError> {
        let _guard = self.lock.lock().await;
        let arn = text(&b["ResourceArn"]);
        let (kind, id, mut r) = [
            "endpoint",
            "rule",
            "querylog",
            "domainlist",
            "rulegroup",
            "groupassociation",
        ]
        .into_iter()
        .find_map(|kind| {
            self.all(ctx, kind)
                .into_iter()
                .find(|(_, r)| r.view["Arn"] == arn)
                .map(|(id, r)| (kind, id, r))
        })
        .ok_or_else(|| missing("Resource", arn))?;
        match op {
            "ListTagsForResource" => {
                let tags = r
                    .tags
                    .iter()
                    .map(|(k, v)| (k.clone(), json!({"Key": k, "Value": v})))
                    .collect();
                let (tags, next) = page(b, tags)?;
                let mut out = json!({ "Tags": tags });
                if !next.is_null() {
                    out["NextToken"] = next;
                }
                return Ok(out);
            }
            "TagResource" => {
                r.tags.extend(tags_of(&b["Tags"])?);
                if r.tags.len() > 200 {
                    return Err(error("LimitExceededException", "at most 200 tags"));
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
impl ServiceFacade for Resolver {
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
        let name = meta.name;
        let out = match name {
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                self.tagging(ctx, name, b).await
            }
            // Subnets are looked up in EC2.
            "CreateResolverEndpoint" => self.create_endpoint(ctx, b).await,
            "AssociateResolverEndpointIpAddress" => self.add_ip(ctx, b).await,
            _ => {
                let _guard = self.lock.lock().await;
                match name {
                    "CreateResolverQueryLogConfig" => self.create_query_log(ctx, b).await,
                    n => self
                        .endpoint_op(ctx, n, b)
                        .or_else(|| self.rule_op(ctx, n, b))
                        .or_else(|| self.query_log_op(ctx, n, b))
                        .or_else(|| self.firewall_op(ctx, n, b))
                        .unwrap_or_else(|| Err(CloudError::not_implemented("route53resolver", n))),
                }
            }
        }?;
        Ok(OpOutput::json(out))
    }
}
