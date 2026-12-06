//! Cross-service delivery over the event bus. A facade that produces events for another
//! service's resources (object notifications to a topic, a queue or an event bus) sends a
//! request to that service's handler, which the target facade registers by kind. Neither
//! facade depends on the other, and delivery gets the bus's retries and dead letters.

use mcle_sdk::host::EventFilter;
use mcle_sdk::{
    CloudError, CloudEvent, CloudId, EventSubscriber, Host, Principal, RequestContext, Scope,
};
use serde_json::{json, Value};
use std::sync::Arc;

type Handler = dyn Fn(&RequestContext, &Value) -> Result<(), CloudError> + Send + Sync;

struct Sub {
    service: String,
    handler: Box<Handler>,
}

#[async_trait::async_trait]
impl EventSubscriber for Sub {
    async fn deliver(&self, e: &CloudEvent) -> Result<(), String> {
        let ctx = context(e, &self.service)?;
        (self.handler)(&ctx, &e.data["input"]).map_err(|err| err.message)
    }
}

fn context(e: &CloudEvent, service: &str) -> Result<RequestContext, String> {
    let scope: Scope =
        serde_json::from_value(e.data["scope"].clone()).map_err(|err| err.to_string())?;
    let cloud = CloudId::from_name(e.data["cloud"].as_str().unwrap_or_default());
    Ok(RequestContext {
        request_id: e.id.clone(),
        sandbox: e.sandbox.clone(),
        cloud,
        service: service.to_string(),
        op: e.kind.clone(),
        principal: Principal::anonymous(),
        scope,
        public_base_url: e.data["baseUrl"].as_str().unwrap_or_default().to_string(),
        protocol: String::new(),
        api_version: None,
    })
}

/// Registers `handler` for requests of `kind` (for example `aws:sns:Publish`).
pub fn on(
    host: &Host,
    service: &str,
    kind: &str,
    handler: impl Fn(&RequestContext, &Value) -> Result<(), CloudError> + Send + Sync + 'static,
) -> u64 {
    host.bus.subscribe(
        EventFilter {
            kind: Some(kind.to_string()),
            source_glob: None,
        },
        Arc::new(Sub {
            service: service.to_string(),
            handler: Box::new(handler),
        }),
    )
}

/// Sends `input` to the handler of `kind`, which runs with `scope` in the sandbox of `ctx`.
/// `target` names the resource, for dead-letter inspection.
pub fn send(
    host: &Host,
    ctx: &RequestContext,
    scope: &Scope,
    kind: &str,
    target: &str,
    input: Value,
) {
    host.bus.publish(CloudEvent {
        id: host.ids.uuid().to_string(),
        source: target.to_string(),
        kind: kind.to_string(),
        time: host.clock.now(),
        data: json!({
            "scope": scope,
            "cloud": ctx.cloud,
            "baseUrl": ctx.public_base_url,
            "input": input,
        }),
        sandbox: ctx.sandbox.clone(),
    });
}
