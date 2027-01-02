#![forbid(unsafe_code)]
//! Amazon MQ: brokers, users, configurations and tags. With `--sidecars` each broker is a
//! real ActiveMQ or RabbitMQ container; without it the broker is a record.

#[path = "../gen/mod.rs"]
pub mod gen;

mod broker;
mod catalog;
mod config;

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::{CrudRecord, CrudTarget};
use mcle_sdk::{
    error::ErrorKind, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, Scope, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Mutex, MutexGuard};

const BROKER: &str = "mq-broker";
const CONFIGURATION: &str = "mq-configuration";

pub(crate) fn bad(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::InvalidArgument, message)
        .with_code("BadRequestException")
        .with_status(400)
}

pub(crate) fn not_found(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::NotFound, message)
        .with_code("NotFoundException")
        .with_status(404)
}

pub(crate) fn conflict(message: impl Into<String>) -> CloudError {
    CloudError::new(ErrorKind::Conflict, message)
        .with_code("ConflictException")
        .with_status(409)
}

pub(crate) fn str_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn account_region(ctx: &RequestContext) -> (String, String) {
    match &ctx.scope {
        Scope::Aws { account, region } => (account.clone(), region.clone()),
        _ => ("000000000000".into(), "us-east-1".into()),
    }
}

fn parent(ctx: &RequestContext) -> String {
    let (a, r) = account_region(ctx);
    format!("{a}/{r}")
}

/// A record without the fields MCLE keeps for itself.
pub(crate) fn public(mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        o.retain(|k, _| !k.starts_with('_'));
    }
    body
}

/// A record as a response shows it: without MCLE's own fields, and with the engine type
/// spelled as its creator did (`ActiveMQ`, `ACTIVEMQ`), which clients compare literally.
pub(crate) fn shown(record: &Value) -> Value {
    let mut out = public(record.clone());
    if let Some(spelled) = record["_spelled"].as_str() {
        out["engineType"] = json!(spelled);
    }
    out
}

/// The tags of a request merged into `current`.
pub(crate) fn tags(new: &Value, mut current: Map<String, Value>) -> Result<Value, CloudError> {
    match new {
        Value::Null => {}
        Value::Object(o) => {
            for (k, v) in o {
                if k.is_empty() || k.len() > 128 || k.starts_with("aws:") {
                    return Err(bad(format!("The tag key {k:?} is not valid.")));
                }
                let v = v.as_str().filter(|v| v.len() <= 256);
                let v = v.ok_or_else(|| bad(format!("The value of tag {k} is not valid.")))?;
                current.insert(k.clone(), json!(v));
            }
        }
        _ => return Err(bad("tags must be a map.")),
    }
    if current.len() > 50 {
        return Err(bad("A resource can have at most 50 tags."));
    }
    Ok(Value::Object(current))
}

/// One page of `items`, and the token of the next.
pub(crate) fn page(
    items: Vec<Value>,
    input: &OpInput,
) -> Result<(Vec<Value>, Option<String>), CloudError> {
    let size = match input.query("maxResults") {
        None => 100,
        Some(n) => n
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=100).contains(n))
            .ok_or_else(|| bad("maxResults must be from 1 to 100."))?,
    };
    let start = match input.query("nextToken") {
        None => 0,
        Some(t) => t
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= items.len())
            .ok_or_else(|| bad("The nextToken is not valid."))?,
    };
    let end = items.len().min(start + size);
    let next = (end < items.len()).then(|| end.to_string());
    Ok((items[start..end].to_vec(), next))
}

pub(crate) fn paged(key: &str, items: Vec<Value>, input: &OpInput) -> Result<Value, CloudError> {
    let (list, next) = page(items, input)?;
    let mut out = json!({ key: list });
    if let Some(next) = next {
        out["nextToken"] = json!(next);
    }
    Ok(out)
}

pub(crate) struct State {
    crud: CrudEngine,
    host: Host,
    /// Serialises read-modify-write of records.
    changes: Mutex<()>,
}

pub struct Mq(Arc<State>);

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Mq(Arc::new(State {
        crud: CrudEngine::new(host),
        host: host.clone(),
        changes: Mutex::new(()),
    })))
}

impl State {
    pub(crate) fn lock(&self) -> MutexGuard<'_, ()> {
        self.changes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn now(&self) -> String {
        self.host
            .clock
            .now()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    }

    pub(crate) fn record(&self, ctx: &RequestContext, ty: &str, id: &str) -> Option<CrudRecord> {
        self.crud
            .get(&ctx.sandbox, ty, &format!("{}/{id}", parent(ctx)))
    }

    pub(crate) fn records(&self, ctx: &RequestContext, ty: &str) -> Vec<CrudRecord> {
        let here = format!("{}/", parent(ctx));
        let mut all: Vec<CrudRecord> = self
            .crud
            .list(&ctx.sandbox, ty, "")
            .into_iter()
            .filter(|r| r.id.starts_with(&here))
            .collect();
        all.sort_by(|a, b| a.created.cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
        all
    }

    pub(crate) fn insert(
        &self,
        ctx: &RequestContext,
        ty: &str,
        id: &str,
        body: Value,
    ) -> Result<(), CloudError> {
        let target = CrudTarget {
            id: format!("{}/{id}", parent(ctx)),
            name: id.to_string(),
            parent: parent(ctx),
        };
        self.crud.create(&ctx.sandbox, ty, &target, body)?;
        Ok(())
    }

    pub(crate) fn save(
        &self,
        ctx: &RequestContext,
        record: CrudRecord,
        body: Value,
    ) -> Result<(), CloudError> {
        self.crud.replace(&ctx.sandbox, record, body)?;
        Ok(())
    }

    pub(crate) fn erase(&self, ctx: &RequestContext, record: &CrudRecord) {
        self.crud
            .delete(&ctx.sandbox, &record.resource_type, &record.id);
    }

    /// The record a tag operation names by ARN.
    fn tagged(&self, ctx: &RequestContext, input: &OpInput) -> Result<CrudRecord, CloudError> {
        let arn = input.param("ResourceArn").unwrap_or_default();
        let (ty, id) = match arn.split(':').collect::<Vec<_>>()[..] {
            [_, _, "mq", _, _, "broker", _, id] => (BROKER, id),
            [_, _, "mq", _, _, "configuration", id] => (CONFIGURATION, id),
            _ => return Err(bad(format!("{arn} is not an Amazon MQ resource ARN."))),
        };
        self.record(ctx, ty, id)
            .filter(|r| r.body["arn"] == arn || r.body["brokerArn"] == arn)
            .ok_or_else(|| not_found(format!("{arn} does not exist.")))
    }

    fn tag_op(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _guard = self.lock();
        let record = self.tagged(ctx, input)?;
        let mut body = record.body.clone();
        let mut current = body["tags"].as_object().cloned().unwrap_or_default();
        match op {
            "ListTags" => return Ok(OpOutput::json(json!({ "tags": current }))),
            "CreateTags" => body["tags"] = tags(&input.body["tags"], current)?,
            _ => {
                for (k, v) in &input.query {
                    if k == "tagKeys" {
                        current.remove(v);
                    }
                }
                body["tags"] = Value::Object(current);
            }
        }
        self.save(ctx, record, body)?;
        Ok(OpOutput::empty(204))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Mq {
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
        let s = &self.0;
        let out = match meta.name {
            "CreateBroker" => s.create_broker(ctx, &input).await,
            "DescribeBroker" => s.describe_broker(ctx, &input),
            "ListBrokers" => s.list_brokers(ctx, &input),
            "UpdateBroker" => s.update_broker(ctx, &input),
            "RebootBroker" => s.reboot_broker(ctx, &input).await,
            "DeleteBroker" => s.delete_broker(ctx, &input).await,
            "CreateUser" | "UpdateUser" | "DeleteUser" => s.change_user(ctx, meta.name, &input),
            // Resource shares are refused, so a broker has none.
            "DescribeSharedResources" => s
                .broker(ctx, &input)
                .map(|_| json!({"sharedResources": []})),
            "DescribeUser" => s.describe_user(ctx, &input),
            "ListUsers" => s.list_users(ctx, &input),
            "CreateConfiguration" => s.create_configuration(ctx, &input),
            "UpdateConfiguration" => s.update_configuration(ctx, &input),
            "DescribeConfiguration" => s.describe_configuration(ctx, &input),
            "DeleteConfiguration" => s.delete_configuration(ctx, &input),
            "ListConfigurations" => s.list_configurations(ctx, &input),
            "DescribeConfigurationRevision" => s.describe_revision(ctx, &input),
            "ListConfigurationRevisions" => s.list_revisions(ctx, &input),
            "DescribeBrokerEngineTypes" => catalog::engine_types(&input),
            "DescribeBrokerInstanceOptions" => catalog::instance_options(ctx, &input),
            "CreateTags" | "DeleteTags" | "ListTags" => return s.tag_op(ctx, meta.name, &input),
            name => Err(CloudError::not_implemented("mq", name)),
        }?;
        Ok(OpOutput::json(out))
    }
}
