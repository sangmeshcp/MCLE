#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod archive;
mod bus;
mod buses;
mod destinations;

use destinations::Destinations;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_queue::QueueEngine;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::Value;
use std::sync::Arc;

/// Rules and their targets are CRUD records. PutEvents matches each event against the bus's
/// enabled rules and delivers it to their SQS targets through the queue engine.
pub struct Events {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    destinations: Destinations,
    host: Host,
    /// For the task a replay runs on.
    me: std::sync::OnceLock<std::sync::Weak<Events>>,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let f = Arc::new(Events {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        queues: QueueEngine::new(host),
        destinations: Destinations::new(host),
        host: host.clone(),
        me: Default::default(),
    });
    // Set once, here.
    let _ = f.me.set(Arc::downgrade(&f));
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    mcle_engine_pubsub::relay::on(host, "events", "aws:events:PutEvents", move |ctx, input| {
        let Some(handler) = handler.upgrade() else {
            return Ok(());
        };
        handler.put_events(ctx, input).map(|_| ())
    });
    f
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for Events {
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
        if destinations::handles(meta.name) {
            return self
                .destinations
                .handle(ctx, meta.name, &input)
                .await
                .map(OpOutput::json);
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if archive::handles(meta.name) {
            return self.archive_op(ctx, meta.name, &input).map(OpOutput::json);
        }
        if buses::handles(meta.name, &input) {
            return self.bus_op(ctx, meta.name, &input).map(OpOutput::json);
        }
        let mut input = input;
        self.qualify(ctx, meta.name, &mut input)?;
        if matches!(meta.name, "ListRules" | "EnableRule" | "DisableRule") {
            return self.rule_op(ctx, meta, input).map(OpOutput::json);
        }
        if meta.crud.is_none() {
            return self.custom(ctx, meta.name, &input).map(OpOutput::json);
        }
        if meta.name == "PutRule" {
            if let Some(p) = input.body_str("EventPattern") {
                bus::check_pattern(p)?;
            }
        }
        if meta.name == "PutRule" {
            let name = input.body_str("Name").unwrap_or_default().to_string();
            let mut out = self.generic.serve_now(ctx, meta, input)?;
            if let Body::Json(v) = &mut out.body {
                v["RuleArn"] = bus::rule_arn(ctx, &name).into();
            }
            return Ok(out);
        }
        match meta.name {
            "TagResource" => self.tag_resource(ctx, meta, input),
            "DescribeRule" => {
                let mut out = self.generic.serve_now(ctx, meta, input)?;
                Self::unqualify(&mut out);
                Ok(out)
            }
            _ => self.generic.serve_now(ctx, meta, input),
        }
    }
}

impl Events {
    /// Merges the new tags into the rule's existing ones by key.
    fn tag_resource(
        &self,
        ctx: &RequestContext,
        meta: &'static OpMeta,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let list = gen::OPS
            .iter()
            .find(|m| m.name == "ListTagsForResource")
            .ok_or_else(|| CloudError::internal("ListTagsForResource missing"))?;
        let current = self.generic.serve_now(ctx, list, input.clone())?;
        let mut merged: Vec<Value> = match &current.body {
            Body::Json(v) => v["Tags"].as_array().cloned().unwrap_or_default(),
            _ => Vec::new(),
        };
        for t in input.body["Tags"].as_array().cloned().unwrap_or_default() {
            match merged.iter_mut().find(|m| m["Key"] == t["Key"]) {
                Some(m) => *m = t,
                None => merged.push(t),
            }
        }
        input.body["Tags"] = Value::Array(merged);
        self.generic.serve_now(ctx, meta, input)
    }
}
