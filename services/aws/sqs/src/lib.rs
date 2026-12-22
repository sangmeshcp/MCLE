#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod messages;

use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_engine_queue::QueueEngine;
use mcle_sdk::inspect::{Container, ContainerKind, InspectedMessage};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
};
use mcle_sdk::{CloudId, Inspector, SandboxId};
use std::sync::Arc;

/// SQS queues are CRUD records; their messages live in the queue engine under
/// `sqs/{account}/{region}/{name}`.
pub struct Sqs {
    generic: GenericCrudFacade,
    queues: QueueEngine,
    host: Host,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(Sqs {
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
    })
}

#[async_trait::async_trait]
impl ServiceFacade for Sqs {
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

    async fn dispatch(
        &self,
        ctx: &RequestContext,
        op: OpId,
        input: OpInput,
    ) -> Result<OpOutput, CloudError> {
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let out = if meta.crud.is_none() {
            self.message_op(ctx, meta.name, &input).await
        } else {
            if meta.name == "CreateQueue" {
                if let Some(existing) = self.same_queue(ctx, &input).await {
                    return Ok(existing);
                }
            }
            let keep = input.clone();
            match self.generic.serve(ctx, meta, input).await {
                Ok(mut out) => {
                    if let Body::Json(v) = &mut out.body {
                        self.after_crud(ctx, meta.name, &keep, v).map(|_| out)
                    } else {
                        Ok(out)
                    }
                }
                Err(e) => Err(e),
            }
        };
        out.map_err(shape_error)
    }
}

impl Sqs {
    /// CreateQueue on an existing queue succeeds when every given attribute matches.
    async fn same_queue(&self, ctx: &RequestContext, input: &OpInput) -> Option<OpOutput> {
        let name = input.body_str("QueueName")?;
        let op = |n: &str| gen::OPS.iter().find(|m| m.name == n);
        let sub = |body: serde_json::Value| OpInput {
            raw: body.to_string().into(),
            body,
            ..input.clone()
        };
        let (account, region) = messages::scope(ctx);
        let cfg = self
            .queues
            .configure(
                &ctx.sandbox,
                &messages::key(&account, &region, name),
                |_| {},
            )
            .ok()?;
        let url = cfg.meta["url"].as_str()?.to_string();
        let attrs_out = self
            .generic
            .serve(
                ctx,
                op("GetQueueAttributes")?,
                sub(serde_json::json!({ "QueueUrl": url, "AttributeNames": ["All"] })),
            )
            .await
            .ok()?;
        let Body::Json(a) = &attrs_out.body else {
            return None;
        };
        let want = input.body.get("Attributes").and_then(|v| v.as_object());
        let same = want.is_none_or(|w| {
            w.iter()
                .all(|(k, v)| a["Attributes"][k].as_str() == v.as_str())
        });
        same.then(|| OpOutput {
            body: Body::Json(serde_json::json!({ "QueueUrl": url })),
            ..attrs_out
        })
    }
}

/// Error shapes of the SQS model and the query codes they answer to.
const ERRORS: [(&str, &str); 14] = [
    (
        "BatchEntryIdsNotDistinct",
        "AWS.SimpleQueueService.BatchEntryIdsNotDistinct",
    ),
    (
        "BatchRequestTooLong",
        "AWS.SimpleQueueService.BatchRequestTooLong",
    ),
    (
        "EmptyBatchRequest",
        "AWS.SimpleQueueService.EmptyBatchRequest",
    ),
    (
        "InvalidBatchEntryId",
        "AWS.SimpleQueueService.InvalidBatchEntryId",
    ),
    (
        "MessageNotInflight",
        "AWS.SimpleQueueService.MessageNotInflight",
    ),
    (
        "PurgeQueueInProgress",
        "AWS.SimpleQueueService.PurgeQueueInProgress",
    ),
    (
        "QueueDeletedRecently",
        "AWS.SimpleQueueService.QueueDeletedRecently",
    ),
    (
        "QueueDoesNotExist",
        "AWS.SimpleQueueService.NonExistentQueue",
    ),
    ("QueueNameExists", "QueueAlreadyExists"),
    ("ReceiptHandleIsInvalid", "ReceiptHandleIsInvalid"),
    (
        "TooManyEntriesInBatchRequest",
        "AWS.SimpleQueueService.TooManyEntriesInBatchRequest",
    ),
    (
        "UnsupportedOperation",
        "AWS.SimpleQueueService.UnsupportedOperation",
    ),
    ("ResourceNotFoundException", "ResourceNotFoundException"),
    ("OverLimit", "OverLimit"),
];

/// SQS's JSON errors name the model's error shape; the query code goes in `queryError`.
fn shape_error(e: CloudError) -> CloudError {
    match ERRORS
        .iter()
        .find(|(shape, q)| *q == e.code || *shape == e.code)
    {
        Some((shape, q)) => {
            let q = q.to_string();
            e.with_code(*shape)
                .with_details(serde_json::json!({ "queryError": q }))
        }
        None => e,
    }
}

impl Inspector for Sqs {
    fn containers(&self, sb: &SandboxId) -> Vec<Container> {
        self.queues
            .list(sb, "sqs/")
            .into_iter()
            .map(|(key, _)| {
                let name = key.rsplit('/').next().unwrap_or(&key).to_string();
                Container::new(Some(CloudId::AWS), "sqs", ContainerKind::Queue, name, key)
            })
            .collect()
    }

    fn messages(&self, sb: &SandboxId, id: &str, limit: usize) -> Vec<InspectedMessage> {
        let mut out = self.queues.inspect(sb, id, limit);
        let stored = self
            .queues
            .browse(sb, id, 0, usize::MAX)
            .unwrap_or_default();
        for m in &mut out {
            let attributes = stored
                .iter()
                .find(|s| s.id == m.id)
                .and_then(|s| s.meta["attributes"].as_object());
            m.attributes = attributes
                .into_iter()
                .flatten()
                .map(|(name, a)| {
                    let value = a["StringValue"].as_str().or(a["BinaryValue"].as_str());
                    (name.clone(), value.unwrap_or_default().to_string())
                })
                .collect();
        }
        out
    }
}
