#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{self, defaults, Kind, Ocids};
use mcle_engine_pubsub::{relay, Push, Pusher, Retry};
use mcle_sdk::SandboxId;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, ServiceFacade, ServiceManifest,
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
    host: Host,
    ocids: Ocids,
    pusher: Pusher,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let f = Arc::new(Notifications {
        host: host.clone(),
        ocids: Ocids::new(host),
        pusher: Pusher::new(host, "ons"),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    relay::on(host, "ons", "oci:ons:Publish", move |ctx, input| {
        let Some(handler) = handler.upgrade() else {
            return Ok(());
        };
        handler
            .send(
                ctx,
                input["topicId"].as_str().unwrap_or_default(),
                input["body"].as_str().unwrap_or_default(),
                input["messageType"].as_str().unwrap_or("JSON"),
                input["title"].as_str(),
            )
            .map(|_| ())
    });
    f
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

/// The token of a subscription's confirmation links, kept off what is read back.
const TOKEN: &str = "x-mcle-token";

fn shown(v: &mut Value) {
    if let Some(m) = v.as_object_mut() {
        m.remove(TOKEN);
    }
    deliver_policy(v);
}

/// Subscriptions are read back with the policy as a JSON string under `deliverPolicy`.
fn deliver_policy(v: &mut Value) {
    if let Some(p) = v.get("deliveryPolicy").filter(|p| p.is_object()).cloned() {
        v["deliverPolicy"] = json!(p.to_string());
    }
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

    /// Delivers to the topic's HTTPS and function subscriptions; other protocols are accepted
    /// and not sent.
    fn publish(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let topic = input.param("topicId").unwrap_or_default();
        let body = input.body["body"].as_str().unwrap_or_default();
        let kind = input
            .header("messagetype")
            .unwrap_or("JSON")
            .to_ascii_uppercase();
        let out = self.send(ctx, topic, body, &kind, input.body["title"].as_str())?;
        Ok(OpOutput::json(out))
    }

    fn send(
        &self,
        ctx: &RequestContext,
        topic: &str,
        body: &str,
        kind: &str,
        title: Option<&str>,
    ) -> Result<Value, CloudError> {
        self.ocids.get(ctx, &KINDS[0], topic)?;
        if body.is_empty() {
            return Err(ocid::invalid("body must not be empty"));
        }
        let kind = kind.to_string();
        let id = self.ocids.new_ocid(ctx, "onsmessage");
        let at = self.ocids.now();
        for sub in self.ocids.all(ctx, &KINDS[1], None) {
            let protocol = sub["protocol"].as_str().unwrap_or_default();
            if sub["topicId"] != topic || sub["lifecycleState"] == "DELETED" {
                continue;
            }
            if protocol == "ORACLE_FUNCTIONS" {
                let function = sub["endpoint"].as_str().unwrap_or_default();
                relay::send(
                    &self.host,
                    ctx,
                    &ctx.scope,
                    "oci:functions:Invoke",
                    function,
                    json!({"functionId": function, "body": body}),
                );
                continue;
            }
            if !matches!(protocol, "HTTPS" | "CUSTOM_HTTPS") {
                continue;
            }
            let mut headers = vec![
                ("x-oci-ns-messageid".to_string(), id.clone()),
                ("x-oci-ns-messagetype".to_string(), kind.clone()),
                ("x-oci-ns-topicocid".to_string(), topic.to_string()),
                ("x-oci-ns-timestamp".to_string(), at.clone()),
            ];
            if let Some(t) = title {
                headers.push(("x-oci-ns-title".to_string(), t.to_string()));
            }
            let json = kind == "JSON";
            headers.push((
                "content-type".to_string(),
                if json {
                    "application/json"
                } else {
                    "text/plain"
                }
                .to_string(),
            ));
            self.pusher.push(
                &ctx.sandbox,
                Push {
                    method: String::new(),
                    url: sub["endpoint"].as_str().unwrap_or_default().to_string(),
                    headers,
                    body: body.to_string(),
                },
                Retry::default(),
            );
        }
        Ok(json!({"messageId": id, "timeStamp": at}))
    }

    /// Confirmation and unsubscription links, and the message that carries them. A link's
    /// token names its sandbox, as following it takes no credential.
    fn confirmation(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default();
        let mut sub = self.ocids.get(ctx, &KINDS[1], id)?;
        let endpoint = sub["endpoint"].as_str().unwrap_or_default().to_string();
        let protocol = sub["protocol"].as_str().unwrap_or_default().to_string();
        let topic = sub["topicId"].as_str().unwrap_or_default().to_string();
        let base = &ctx.public_base_url;
        let link = |page: &str, token: &str| {
            format!("{base}/20181201/subscriptions/{id}/{page}?token={token}&protocol={protocol}")
        };
        if op == "ResendSubscriptionConfirmation" {
            let token = match sub[TOKEN].as_str() {
                Some(t) => t.to_string(),
                None => {
                    let sandbox: String =
                        ctx.sandbox.0.bytes().map(|b| format!("{b:02x}")).collect();
                    format!("mclesub-{sandbox}-{}", self.host.ids.hex(48))
                }
            };
            self.ocids
                .update(ctx, &KINDS[1], id, &json!({ TOKEN: token }))?;
            if matches!(protocol.as_str(), "HTTPS" | "CUSTOM_HTTPS") {
                let url = link("confirmation", &token);
                self.pusher.push(
                    &ctx.sandbox,
                    Push {
                        method: String::new(),
                        url: endpoint,
                        headers: vec![
                            ("x-oci-ns-confirmationurl".into(), url.clone()),
                            ("x-oci-ns-messagetype".into(), "JSON".into()),
                            ("x-oci-ns-topicocid".into(), topic),
                            ("content-type".into(), "application/json".into()),
                        ],
                        body: json!({"ConfirmationURL": url, "TopicId": sub["topicId"]})
                            .to_string(),
                    },
                    Retry::default(),
                );
            }
            shown(&mut sub);
            return Ok(ocid::one(sub));
        }
        let token = input.query("token").unwrap_or_default();
        if token.is_empty()
            || sub[TOKEN].as_str() != Some(token)
            || input.query("protocol") != Some(protocol.as_str())
        {
            return Err(ocid::not_found("Subscription", id));
        }
        if op == "GetUnsubscription" {
            self.ocids.delete(ctx, &KINDS[1], id)?;
            return Ok(OpOutput::json(json!("Unsubscribed")));
        }
        self.ocids
            .update(ctx, &KINDS[1], id, &json!({"lifecycleState": "ACTIVE"}))?;
        let name = self.ocids.get(ctx, &KINDS[0], &topic)?["name"].clone();
        Ok(OpOutput::json(json!({
            "topicName": name,
            "topicId": topic,
            "endpoint": endpoint,
            "unsubscribeUrl": link("unsubscription", token),
            "message": "Subscription confirmed",
            "subscriptionId": id,
        })))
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
        if op == "PublishMessage" {
            return self.publish(ctx, input);
        }
        if matches!(
            op,
            "ResendSubscriptionConfirmation" | "GetConfirmSubscription" | "GetUnsubscription"
        ) {
            return self.confirmation(ctx, op, input);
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
        let mut out = self
            .ocids
            .serve(ctx, &KINDS, op, &input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("ons", op)))?;
        if let Body::Json(v) = &mut out.body {
            match v {
                Value::Array(items) => items.iter_mut().for_each(shown),
                other => shown(other),
            }
        }
        Ok(out)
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

    fn restored(&self, sandboxes: &[SandboxId]) {
        self.pusher.restored(sandboxes);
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
