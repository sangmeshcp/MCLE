#![forbid(unsafe_code)]

//! Resource shares, invitations and customer managed permissions. Sharing grants no access.

#[path = "../gen/mod.rs"]
pub mod gen;

mod permissions;
mod shares;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

pub struct Ram {
    host: Host,
    /// Shares, invitations and permissions of every account of a region, since accounts
    /// see one another's.
    store: Store<Value>,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Ram {
        host: host.clone(),
        store: Store::new(host.state.clone(), "ram"),
        lock: tokio::sync::Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("InvalidParameterException", message)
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

pub(crate) fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

pub(crate) fn add_tags(tags: &mut Value, given: &Value) -> Result<(), CloudError> {
    let mut map: Map<String, Value> = tags.as_object().cloned().unwrap_or_default();
    for t in given.as_array().into_iter().flatten() {
        let key = text(&t["key"]);
        let value = text(&t["value"]);
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") || value.len() > 256 {
            return Err(error(
                "InvalidParameterException",
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        map.insert(key.into(), json!(value));
    }
    if map.len() > 50 {
        return Err(error("TagLimitExceededException", "at most 50 tags"));
    }
    *tags = Value::Object(map);
    Ok(())
}

pub(crate) fn tag_list(tags: &Value) -> Value {
    tags.as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| json!({ "key": k, "value": v }))
        .collect()
}

/// `{member: [...], nextToken}` of items sorted by key.
pub(crate) fn listing(
    b: &Value,
    member: &str,
    mut items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match &b["maxResults"] {
        Value::Null => 100,
        v => v
            .as_u64()
            .filter(|n| (1..=500).contains(n))
            .ok_or_else(|| invalid("maxResults must be between 1 and 500"))?,
    };
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = text(&b["nextToken"]);
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut page = Vec::new();
    let mut last = String::new();
    for (k, v) in rest.by_ref().take(size as usize) {
        last = k;
        page.push(v);
    }
    let mut out = Map::new();
    out.insert(member.into(), Value::Array(page));
    if rest.next().is_some() {
        out.insert("nextToken".into(), json!(last));
    }
    Ok(Value::Object(out))
}

impl Ram {
    pub(crate) fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    pub(crate) fn arn(&self, ctx: &RequestContext, resource: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:ram:{region}:{account}:{resource}")
    }

    fn key(ctx: &RequestContext, kind: &str, id: &str) -> String {
        let (_, region) = location(ctx);
        format!("{region}/{kind}/{id}")
    }

    pub(crate) fn get(&self, ctx: &RequestContext, kind: &str, id: &str) -> Option<Value> {
        self.store.get(&ctx.sandbox, &Self::key(ctx, kind, id))
    }

    pub(crate) fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        v: &Value,
    ) -> Result<(), CloudError> {
        self.store.put(&ctx.sandbox, &Self::key(ctx, kind, id), v)
    }

    pub(crate) fn delete(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.store.delete(&ctx.sandbox, &Self::key(ctx, kind, id));
    }

    pub(crate) fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<Value> {
        self.store
            .list(&ctx.sandbox, &Self::key(ctx, kind, ""))
            .into_iter()
            .map(|(_, v)| v)
            .collect()
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Ram {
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
        let mut b = input.body.clone();
        // DELETE operations carry their members in the query string.
        for (k, v) in &input.query {
            if b.is_null() {
                b = json!({});
            }
            if b[k.as_str()].is_null() {
                b[k.as_str()] = match k.as_str() {
                    "tagKeys" => json!([v]),
                    _ => json!(v),
                };
            }
        }
        let _guard = self.lock.lock().await;
        let name = meta.name;
        let out = self
            .share_op(ctx, name, &b)
            .or_else(|| self.permission_op(ctx, name, &b))
            .unwrap_or_else(|| Err(CloudError::not_implemented("ram", name)))?;
        Ok(OpOutput::json(out))
    }
}
