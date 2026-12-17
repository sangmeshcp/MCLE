#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod publish;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_pubsub::Pusher;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use std::sync::Arc;

/// Topics and subscriptions are CRUD records. Publishing fans out through the filter policies
/// to SQS queues (the queue engine) and HTTP endpoints (push delivery).
pub struct Sns {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    pusher: Pusher,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    let f = Arc::new(Sns {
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
    mcle_engine_pubsub::relay::on(host, "sns", "aws:sns:Publish", move |ctx, input| {
        handler.publish(ctx, input).map(|_| ())
    });
    f
}

#[async_trait::async_trait]
impl ServiceFacade for Sns {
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
        if meta.crud.is_none()
            || matches!(
                meta.name,
                "ListSubscriptionsByTopic" | "ListTagsForResource" | "TagResource"
            )
        {
            return self.custom(ctx, meta.name, &input);
        }
        self.before_crud(ctx, meta.name, &input)?;
        let keep = input.clone();
        let mut out = self.generic.serve(ctx, meta, input).await?;
        self.after_crud(ctx, meta.name, &keep, &mut out)?;
        Ok(out)
    }
}
