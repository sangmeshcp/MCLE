#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod bus;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_queue::QueueEngine;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use std::sync::Arc;

/// Rules and their targets are CRUD records. PutEvents matches each event against the bus's
/// enabled rules and delivers it to their SQS targets through the queue engine.
pub struct Events {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    host: Host,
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
        host: host.clone(),
    });
    let handler = f.clone();
    mcle_engine_pubsub::relay::on(host, "events", "aws:events:PutEvents", move |ctx, input| {
        handler.put_events(ctx, input).map(|_| ())
    });
    f
}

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
        if meta.crud.is_none() {
            return self.custom(ctx, meta.name, &input).map(OpOutput::json);
        }
        if meta.name == "PutRule" {
            if let Some(p) = input.body_str("EventPattern") {
                bus::check_pattern(p)?;
            }
        }
        self.generic.serve(ctx, meta, input).await
    }
}
