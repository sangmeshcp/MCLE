#![forbid(unsafe_code)]

//! Vaults, plans, selections and on-demand jobs. Jobs copy data through the backed-up
//! service's own backup operations.

#[path = "../gen/mod.rs"]
pub mod gen;

mod jobs;
mod plans;
mod vaults;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct Record {
    /// As the Describe or Get operation reports it.
    pub view: Value,
    #[serde(default)]
    pub tags: Map<String, Value>,
    #[serde(default)]
    pub settings: Map<String, Value>,
}

pub struct Backup {
    host: Host,
    store: Store<Record>,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Backup {
        host: host.clone(),
        store: Store::new(host.state.clone(), "backup"),
        lock: tokio::sync::Mutex::new(()),
    })
}

pub(crate) fn error(code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message).with_code(code)
}

pub(crate) fn invalid(message: impl Into<String>) -> CloudError {
    error("InvalidParameterValueException", message)
}

pub(crate) fn missing(what: &str, id: &str) -> CloudError {
    error(
        "ResourceNotFoundException",
        format!("{what} {id} was not found"),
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

pub(crate) fn add_tags(tags: &mut Map<String, Value>, given: &Value) -> Result<(), CloudError> {
    for (k, v) in given.as_object().into_iter().flatten() {
        let value = v.as_str().unwrap_or_default();
        if k.is_empty() || k.len() > 128 || k.starts_with("aws:") || value.len() > 256 {
            return Err(invalid(
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        tags.insert(k.clone(), json!(value));
    }
    match tags.len() {
        0..=50 => Ok(()),
        _ => Err(error("LimitExceededException", "at most 50 tags")),
    }
}

/// `{member: [...], NextToken}` of items sorted by key, paged by the request's query.
pub(crate) fn listing(
    input: &OpInput,
    member: &str,
    mut items: Vec<(String, Value)>,
) -> Result<Value, CloudError> {
    let size = match input.query("maxResults") {
        None => 1000,
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| invalid("maxResults must be between 1 and 1000"))?,
    };
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = input.query("nextToken").unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut page = Vec::new();
    let mut last = String::new();
    for (k, v) in rest.by_ref().take(size) {
        last = k;
        page.push(v);
    }
    let mut out = Map::new();
    out.insert(member.into(), Value::Array(page));
    if rest.next().is_some() {
        out.insert("NextToken".into(), json!(last));
    }
    Ok(Value::Object(out))
}

impl Backup {
    pub(crate) fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    pub(crate) fn arn(ctx: &RequestContext, resource: &str) -> String {
        let (account, region) = location(ctx);
        format!("arn:aws:backup:{region}:{account}:{resource}")
    }

    fn key(ctx: &RequestContext, kind: &str, id: &str) -> String {
        let (account, region) = location(ctx);
        format!("{account}/{region}/{kind}/{id}")
    }

    pub(crate) fn get(&self, ctx: &RequestContext, kind: &str, id: &str) -> Option<Record> {
        self.store.get(&ctx.sandbox, &Self::key(ctx, kind, id))
    }

    pub(crate) fn put(
        &self,
        ctx: &RequestContext,
        kind: &str,
        id: &str,
        r: &Record,
    ) -> Result<(), CloudError> {
        self.store.put(&ctx.sandbox, &Self::key(ctx, kind, id), r)
    }

    pub(crate) fn delete(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.store.delete(&ctx.sandbox, &Self::key(ctx, kind, id));
    }

    pub(crate) fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<(String, Record)> {
        let prefix = Self::key(ctx, kind, "");
        self.store
            .list(&ctx.sandbox, &prefix)
            .into_iter()
            .map(|(k, r)| (k[prefix.len()..].to_string(), r))
            .collect()
    }

    fn tagging(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<Value, CloudError> {
        let arn = input.param("ResourceArn").unwrap_or_default();
        let (kind, id, mut r) = ["vault", "plan", "point"]
            .into_iter()
            .find_map(|kind| {
                let member = match kind {
                    "vault" => "BackupVaultArn",
                    "plan" => "BackupPlanArn",
                    _ => "RecoveryPointArn",
                };
                self.all(ctx, kind)
                    .into_iter()
                    .find(|(_, r)| r.view[member] == arn)
                    .map(|(id, r)| (kind, id, r))
            })
            .ok_or_else(|| missing("Resource", arn))?;
        match op {
            "ListTags" => return Ok(json!({ "Tags": r.tags })),
            "TagResource" => add_tags(&mut r.tags, &input.body["Tags"])?,
            _ => {
                let keys = input.body["TagKeyList"].as_array().into_iter().flatten();
                for k in keys.filter_map(Value::as_str) {
                    r.tags.remove(k);
                }
            }
        }
        self.put(ctx, kind, &id, &r)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Backup {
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
        let _guard = self.lock.lock().await;
        let name = meta.name;
        let out = match name {
            "StartBackupJob" => self.start_backup(ctx, &input.body).await?,
            "StartRestoreJob" => self.start_restore(ctx, &input.body).await?,
            "DeleteRecoveryPoint" => self.delete_point(ctx, &input).await?,
            "TagResource" | "UntagResource" | "ListTags" => self.tagging(ctx, name, &input)?,
            _ => self
                .vault_op(ctx, name, &input)
                .or_else(|| self.plan_op(ctx, name, &input))
                .or_else(|| self.job_op(ctx, name, &input))
                .unwrap_or_else(|| Err(CloudError::not_implemented("backup", name)))?,
        };
        Ok(OpOutput::json(out))
    }
}
