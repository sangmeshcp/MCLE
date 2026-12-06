#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod filter;
mod messages;

use mcle_cloud_gcp::iam;
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_pubsub::Pusher;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::error::ErrorKind;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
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
        pusher: Pusher::new(host),
        host: host.clone(),
    });
    let handler = f.clone();
    mcle_engine_pubsub::relay::on(host, "pubsub", "gcp:pubsub:Publish", move |ctx, input| {
        let topic = input["topic"].as_str().unwrap_or_default();
        handler
            .publish(ctx, topic, input["message"].clone())
            .map(|_| ())
    });
    f
}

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

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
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
        let name = iam::resource_name(&input);
        if meta.crud.is_none() {
            return self
                .data_op(ctx, meta.name, &name, &input)
                .await
                .map(OpOutput::json);
        }
        self.before_crud(ctx, meta.name, &input)?;
        let out = self.generic.serve(ctx, meta, input).await?;
        self.after_crud(ctx, meta.name, &name);
        Ok(out)
    }
}
