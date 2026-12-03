#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static KINDS: [Kind; 2] = [
    Kind::new("Topic", "Topics", "topicId", "onstopic", "ACTIVE"),
    Kind::new(
        "Subscription",
        "Subscriptions",
        "subscriptionId",
        "onssubscription",
        "ACTIVE",
    ),
];

/// Notifications: topics and their subscriptions.
pub struct Notifications {
    ocids: Ocids,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(Notifications {
        ocids: Ocids::new(host),
    })
}

fn fill(kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    match kind.noun {
        "Topic" => defaults(b, json!({"description": null})),
        "Subscription" => defaults(
            b,
            json!({"deliveryPolicy": {"backoffRetryPolicy": {"maxRetryDuration": 7200000, "policyType": "EXPONENTIAL"}}}),
        ),
        _ => {}
    }
    Ok(())
}

impl Notifications {
    /// Topics are identified by `topicId` and carry the endpoint messages are published to.
    fn create_topic(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let mut b = input.body.as_object().cloned().unwrap_or_default();
        let name = b.get("name").and_then(Value::as_str).unwrap_or_default();
        let compartment = b.get("compartmentId").and_then(Value::as_str);
        if self
            .ocids
            .all(ctx, &KINDS[0], compartment)
            .iter()
            .any(|t| t["name"] == name)
        {
            return Err(ocid::conflict(format!(
                "A topic named {name} already exists"
            )));
        }
        let id = self.ocids.new_ocid(ctx, KINDS[0].ocid);
        let region = Ocids::region(ctx);
        let short = id.rsplit('.').next().unwrap_or_default()[..10].to_string();
        defaults(
            &mut b,
            json!({
                "id": id,
                "topicId": id,
                "shortTopicId": short,
                "apiEndpoint": format!("https://notification.{region}.oci.oraclecloud.com"),
                "etag": short,
            }),
        );
        fill(&KINDS[0], &mut b)?;
        self.ocids.create(ctx, &KINDS[0], b).map(ocid::one)
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if op == "CreateTopic" {
            return self.create_topic(ctx, input);
        }
        let mut input = input.clone();
        match op {
            "CreateSubscription" => {
                self.ocids
                    .inherit(ctx, &KINDS[0], &mut input.body, "topicId", &[])?;
            }
            "DeleteTopic" => {
                let id = input.param("topicId").unwrap_or_default();
                for sub in self.ocids.all(ctx, &KINDS[1], None) {
                    if sub["topicId"] == id {
                        self.ocids.delete(
                            ctx,
                            &KINDS[1],
                            sub["id"].as_str().unwrap_or_default(),
                        )?;
                    }
                }
            }
            _ => {}
        }
        self.ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("ons", op)))
    }
}

#[async_trait::async_trait]
impl ServiceFacade for Notifications {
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
        self.handle(ctx, meta.name, &input)
    }
}
