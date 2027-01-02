#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod mobile;
mod protection;
mod publish;
mod sms;
mod topics;

use mcle_cloud_aws::{query, xml};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_mail::MailEngine;
use mcle_engine_pubsub::Pusher;
use mcle_engine_queue::QueueEngine;
use mcle_sdk::SandboxId;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, Inspector, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest, Store,
};
use std::sync::Arc;

/// Topics and subscriptions are CRUD records. Publishing fans out through the filter policies
/// to SQS queues (the queue engine) and HTTP endpoints (push delivery). Text messages go to
/// the mail engine.
pub struct Sns {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    pusher: Pusher,
    mail: MailEngine,
    sms: Store<serde_json::Value>,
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
        pusher: Pusher::new(host, "sns"),
        mail: MailEngine::new(host),
        sms: Store::new(host.state.clone(), "sns-sms-attributes"),
        host: host.clone(),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    mcle_engine_pubsub::relay::on(host, "sns", "aws:sns:Publish", move |ctx, input| {
        let Some(handler) = handler.upgrade() else {
            return Ok(());
        };
        handler.publish(ctx, input).map(|_| ())
    });
    f
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
    fn inspector(&self) -> Option<&dyn Inspector> {
        Some(self)
    }

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.pusher.restored(sandboxes);
    }

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        if meta.name.contains("Platform") || meta.name.contains("Endpoint") {
            let out = self.mobile_op(ctx, meta.name, &input)?;
            // The query protocol writes these maps as entry lists.
            let style = xml::Style {
                default_item: "member",
                hint: &|k| (k == "xml.map.Attributes").then_some("true"),
                rename: xml::same,
                wire: false,
            };
            return Ok(query::render_with(
                meta.name,
                "",
                &ctx.request_id,
                &out,
                &style,
            ));
        }
        if meta.crud.is_none()
            || matches!(
                meta.name,
                "ListSubscriptionsByTopic"
                    | "ListTagsForResource"
                    | "TagResource"
                    | "UntagResource"
            )
        {
            return self.custom(ctx, meta.name, &input);
        }
        if let Some(out) = self.topic_op(ctx, meta.name, &input)? {
            return Ok(out);
        }
        self.before_crud(ctx, meta.name, &input)?;
        let keep = input.clone();
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        self.after_crud(ctx, meta.name, &keep, &mut out)?;
        Ok(out)
    }
}
