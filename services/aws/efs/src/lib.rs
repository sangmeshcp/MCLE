#![forbid(unsafe_code)]

//! File systems, mount targets and access points. Control plane only: nothing serves NFS.

#[path = "../gen/mod.rs"]
pub mod gen;

mod filesystems;
mod mounts;

use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    Scope, ServiceFacade, ServiceManifest, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

pub(crate) type Tags = BTreeMap<String, String>;

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct Record {
    /// As the Describe operations report it.
    pub view: Value,
    #[serde(default)]
    pub tags: Tags,
    /// Settings read by their own operations.
    #[serde(default)]
    pub settings: Map<String, Value>,
}

pub struct Efs {
    host: Host,
    store: Store<Record>,
    lock: tokio::sync::Mutex<()>,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Efs {
        host: host.clone(),
        store: Store::new(host.state.clone(), "efs"),
        lock: tokio::sync::Mutex::new(()),
    })
}

/// An EFS error, which repeats its code in the body.
pub(crate) fn error(status: u16, code: &str, message: impl Into<String>) -> CloudError {
    CloudError::invalid(message)
        .with_code(code)
        .with_status(status)
        .with_details(json!({ "ErrorCode": code }))
}

pub(crate) fn bad(message: impl Into<String>) -> CloudError {
    error(400, "BadRequest", message)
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

pub(crate) fn add_tags(tags: &mut Tags, given: &Value) -> Result<(), CloudError> {
    for t in given.as_array().into_iter().flatten() {
        let key = text(&t["Key"]);
        let value = text(&t["Value"]);
        if key.is_empty() || key.len() > 128 || key.starts_with("aws:") || value.len() > 256 {
            return Err(bad(
                "a tag key is 1 to 128 characters not starting with aws:, its value at most 256",
            ));
        }
        tags.insert(key.into(), value.into());
    }
    match tags.len() {
        0..=50 => Ok(()),
        _ => Err(bad("at most 50 tags")),
    }
}

pub(crate) fn tag_list(tags: &Tags) -> Vec<Value> {
    tags.iter()
        .map(|(k, v)| json!({ "Key": k, "Value": v }))
        .collect()
}

/// A record as it is described, with its tags and the name they give.
pub(crate) fn described(r: &Record) -> Value {
    let mut out = r.view.clone();
    out["Tags"] = Value::Array(tag_list(&r.tags));
    if let Some(name) = r.tags.get("Name") {
        out["Name"] = json!(name);
    }
    out
}

/// A page of `items`, sorted by key, after the token in `input`'s query.
pub(crate) fn page(
    input: &OpInput,
    size_name: &str,
    token_name: &str,
    mut items: Vec<(String, Value)>,
) -> Result<(Vec<Value>, Option<String>), CloudError> {
    let size = match input.query(size_name) {
        None => 100,
        Some(s) => s
            .parse::<usize>()
            .ok()
            .filter(|n| *n >= 1)
            .ok_or_else(|| bad(format!("{size_name} must be at least 1")))?
            .min(100),
    };
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let after = input.query(token_name).unwrap_or_default();
    let mut rest = items.into_iter().filter(|(k, _)| k.as_str() > after);
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.by_ref().take(size) {
        last = Some(k);
        out.push(v);
    }
    let next = rest.next().and(last);
    Ok((out, next))
}

impl Efs {
    pub(crate) fn now(&self) -> f64 {
        self.host.clock.now().unix_timestamp() as f64
    }

    pub(crate) fn id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", self.host.ids.hex(17))
    }

    /// Records are kept by region so that replication can make one in another.
    fn key(ctx: &RequestContext, region: Option<&str>, kind: &str, id: &str) -> String {
        let (account, here) = location(ctx);
        format!("{account}/{}/{kind}/{id}", region.unwrap_or(&here))
    }

    pub(crate) fn get(
        &self,
        ctx: &RequestContext,
        region: Option<&str>,
        kind: &str,
        id: &str,
    ) -> Option<Record> {
        self.store
            .get(&ctx.sandbox, &Self::key(ctx, region, kind, id))
    }

    pub(crate) fn put(
        &self,
        ctx: &RequestContext,
        region: Option<&str>,
        kind: &str,
        id: &str,
        r: &Record,
    ) -> Result<(), CloudError> {
        self.store
            .put(&ctx.sandbox, &Self::key(ctx, region, kind, id), r)
    }

    pub(crate) fn delete(&self, ctx: &RequestContext, kind: &str, id: &str) {
        self.store
            .delete(&ctx.sandbox, &Self::key(ctx, None, kind, id));
    }

    pub(crate) fn all(&self, ctx: &RequestContext, kind: &str) -> Vec<(String, Record)> {
        let prefix = Self::key(ctx, None, kind, "");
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
        let resource = input.param("ResourceId").unwrap_or_default();
        let id = resource.rsplit('/').next().unwrap_or_default();
        let (kind, mut r) = match id.starts_with("fsap-") {
            true => ("accesspoint", self.access_point(ctx, id)?),
            false => ("filesystem", self.file_system(ctx, id)?),
        };
        match op {
            "ListTagsForResource" => {
                let items = tag_list(&r.tags)
                    .into_iter()
                    .map(|t| (text(&t["Key"]).to_string(), t))
                    .collect();
                let (tags, next) = page(input, "MaxResults", "NextToken", items)?;
                let mut out = json!({ "Tags": tags });
                if let Some(next) = next {
                    out["NextToken"] = json!(next);
                }
                return Ok(out);
            }
            "TagResource" => add_tags(&mut r.tags, &input.body["Tags"])?,
            _ => {
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        r.tags.remove(v);
                    }
                }
            }
        }
        self.put(ctx, None, kind, id, &r)?;
        Ok(json!({}))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Efs {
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
            "CreateMountTarget" => self.create_mount_target(ctx, &input.body).await?,
            "DeleteMountTarget" => self.delete_mount_target(ctx, &input).await?,
            "ModifyMountTargetSecurityGroups" => self.modify_groups(ctx, &input).await?,
            "TagResource" | "UntagResource" | "ListTagsForResource" => {
                self.tagging(ctx, name, &input)?
            }
            _ => self
                .file_system_op(ctx, name, &input)
                .or_else(|| self.mount_op(ctx, name, &input))
                .unwrap_or_else(|| Err(CloudError::not_implemented("efs", name)))?,
        };
        Ok(OpOutput::json(out))
    }
}
