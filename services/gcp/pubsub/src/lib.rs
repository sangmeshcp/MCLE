#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod filter;
mod messages;
mod schema_check;
mod schemas;
mod snapshots;
mod streaming;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_pubsub::Pusher;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::io::Body;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, MessageSink, MessageSource, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest, StreamOp,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use std::sync::Arc;

/// Topics and subscriptions are CRUD records; each pull subscription's messages live in the
/// queue engine under `pubsub/{subscription}`, and push subscriptions are delivered over HTTP.
pub struct PubSub {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    pusher: Pusher,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let f = Arc::new(PubSub {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
        queues: QueueEngine::new(host),
        pusher: Pusher::new(host, "pubsub"),
        host: host.clone(),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    mcle_engine_pubsub::relay::on(host, "pubsub", "gcp:pubsub:Publish", move |ctx, input| {
        let Some(handler) = handler.upgrade() else {
            return Ok(());
        };
        let topic = input["topic"].as_str().unwrap_or_default();
        handler
            .publish(ctx, topic, input["message"].clone())
            .map(|_| ())
    });
    f
}

/// One page of a list response: `pageSize` (default 100) items from the offset in `pageToken`.
fn paginate(out: &mut OpOutput, input: &OpInput, field: &str) {
    let Body::Json(v) = &mut out.body else { return };
    let Some(items) = v[field].as_array().cloned() else {
        return;
    };
    let size = input
        .query("pageSize")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(100);
    let start = input
        .query("pageToken")
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = start.saturating_add(size).min(items.len());
    v[field] = serde_json::Value::Array(items[start..end].to_vec());
    if end < items.len() {
        v["nextPageToken"] = serde_json::Value::String(end.to_string());
    }
}

static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for PubSub {
    fn manifest(&self) -> &'static ServiceManifest {
        &gen::MANIFEST
    }
    fn routes(&self) -> &'static RouteTable {
        &gen::ROUTES
    }
    fn ops(&self) -> &'static [OpMeta] {
        &gen::OPS
    }
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }
    fn stream_ops(&self) -> &'static [StreamOp] {
        &streaming::STREAMS
    }
    async fn dispatch_stream(
        &self,
        ctx: &RequestContext,
        _op: OpId,
        input: &mut dyn MessageSource,
        output: &mut dyn MessageSink,
    ) -> Result<(), CloudError> {
        self.streaming_pull(ctx, input, output).await
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.pusher.restored(sandboxes);
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        mut input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.ends_with("IamPolicy") || meta.name.ends_with(".testIamPermissions") {
            let name = iam::resource_name(&input);
            let exists = self
                .generic
                .engine()
                .list_all_with_id_prefix(&ctx.sandbox, &name)
                .iter()
                .any(|r| r.id == name);
            if !exists {
                return Err(CloudError::new(
                    ErrorKind::NotFound,
                    format!("Resource '{name}' was not found"),
                )
                .with_code("NOT_FOUND"));
            }
            if let Some(out) = iam::serve_policy_op(&self.host, ctx, meta.name, &name, &input) {
                return out;
            }
        }
        if meta.name.starts_with("projects.schemas.") || meta.name.starts_with("projects.topics.") {
            for at in ["", "/schema", "/schemaSettings", "/topic/schemaSettings"] {
                if let Some(v) = input.body.pointer_mut(at).filter(|v| v.is_object()) {
                    schemas::name_enums(v);
                }
            }
        }
        let name = iam::resource_name(&input);
        let schema = meta.name.starts_with("projects.schemas.");
        let snapshot = meta.name.starts_with("projects.snapshots.")
            || meta.name.ends_with(".snapshots.list")
            || meta.name == "projects.topics.subscriptions.list"
            || meta.name == "projects.subscriptions.detach";
        // Messages wait for one another in their engines, and a pull waits for messages.
        if meta.crud.is_none() && !schema && !snapshot {
            return self
                .data_op(ctx, meta.name, &name, &input)
                .await
                .map(OpOutput::json);
        }
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if schema {
            return self
                .schema_op(ctx, meta.name, &name, &input)
                .map(OpOutput::json);
        }
        if snapshot {
            return self
                .snapshot_op(ctx, meta.name, &name, &input)
                .map(OpOutput::json);
        }
        self.before_crud(ctx, meta.name, &input)?;
        let page = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match meta.name {
            "projects.topics.list" => paginate(&mut out, &page, "topics"),
            "projects.subscriptions.list" => paginate(&mut out, &page, "subscriptions"),
            _ => {}
        }
        self.after_crud(ctx, meta.name, &name);
        Ok(out)
    }
}

impl Inspector for PubSub {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.queues
            .list(sb, "pubsub/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.rsplit('/').next().unwrap_or(&key).to_string();
                Container::new(
                    Some(CloudId::GCP),
                    "pubsub",
                    ContainerKind::Queue,
                    name,
                    key,
                )
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        let mut messages = self.queues.inspect(sb, id, limit);
        // The queue holds the publisher's message in its REST form.
        messages.iter_mut().for_each(messages::unwrap);
        messages
    }
}
