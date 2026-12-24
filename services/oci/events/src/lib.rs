#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_oci::ocid::{defaults, Kind, Ocids};
use mcle_engine_pubsub::relay;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

static KINDS: [Kind; 1] = [Kind::new("Rule", "Rules", "ruleId", "eventrule", "ACTIVE")];

/// Events: rules that route matching events to actions.
pub struct Events {
    ocids: Ocids,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let f = Arc::new(Events {
        ocids: Ocids::new(host),
        host: host.clone(),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    relay::on(host, "events", "oci:events:Emit", move |ctx, input| {
        let Some(handler) = handler.upgrade() else {
            return Ok(());
        };
        handler.route(ctx, input);
        Ok(())
    });
    f
}

/// `*` in a condition string matches any run of characters.
fn glob(pattern: &str, s: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == s;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !s.starts_with(first) || s.len() < first.len() + last.len() || !s.ends_with(last) {
        return false;
    }
    let mut rest = &s[first.len()..s.len() - last.len()];
    for p in &parts[1..parts.len() - 1] {
        match rest.find(p) {
            Some(i) => rest = &rest[i + p.len()..],
            None => return false,
        }
    }
    true
}

/// Whether `event` matches a rule condition: every attribute the condition names must match,
/// a list matches if any of its values does, and an empty condition matches every event.
fn matches(cond: &Value, event: &Value) -> bool {
    match cond {
        Value::Object(m) => m.iter().all(|(k, c)| matches(c, &event[k])),
        Value::Array(a) => a.iter().any(|c| matches(c, event)),
        Value::String(p) => event.as_str().is_some_and(|s| glob(p, s)),
        Value::Null => true,
        c => c == event,
    }
}

fn fill(_kind: &Kind, b: &mut Map<String, Value>) -> Result<(), CloudError> {
    defaults(b, json!({"description": null}));
    Ok(())
}

impl Events {
    /// Sends an event a service emitted in `compartmentId` to the actions of the enabled rules
    /// it matches. Notifications topics are published to; streams and functions are accepted
    /// and not invoked.
    fn route(&self, ctx: &RequestContext, input: &Value) {
        let event = &input["event"];
        let compartment = input["compartmentId"].as_str();
        for rule in self.ocids.all(ctx, &KINDS[0], compartment) {
            if rule["isEnabled"] == false || rule["lifecycleState"] != "ACTIVE" {
                continue;
            }
            let cond = rule["condition"]
                .as_str()
                .and_then(|c| serde_json::from_str::<Value>(c).ok())
                .unwrap_or(Value::Null);
            if !matches(&cond, event) {
                continue;
            }
            for a in rule["actions"]["actions"].as_array().into_iter().flatten() {
                if a["isEnabled"] == false || a["actionType"] != "ONS" {
                    continue;
                }
                let topic = a["topicId"].as_str().unwrap_or_default();
                relay::send(
                    &self.host,
                    ctx,
                    &ctx.scope,
                    "oci:ons:Publish",
                    topic,
                    json!({"topicId": topic, "body": event.to_string(), "messageType": "JSON"}),
                );
            }
        }
    }

    fn handle(
        &self,
        ctx: &RequestContext,
        op: &str,
        input: &OpInput,
    ) -> Result<OpOutput, CloudError> {
        if let Some(out) = self.ocids.serve_work_requests(ctx, op, input) {
            return out;
        }
        self.ocids
            .serve(ctx, &KINDS, op, input, &fill)
            .unwrap_or_else(|| Err(CloudError::not_implemented("events", op)))
    }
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
        self.handle(ctx, meta.name, &input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions() {
        let ev = json!({"eventType": "com.oraclecloud.objectstorage.createobject",
            "data": {"additionalDetails": {"bucketName": "logs-2026"}}});
        assert!(matches(&json!({}), &ev));
        assert!(matches(
            &json!({"eventType": ["com.oraclecloud.objectstorage.deleteobject",
            "com.oraclecloud.objectstorage.createobject"]}),
            &ev
        ));
        assert!(matches(
            &json!({"data": {"additionalDetails": {"bucketName": "logs-*"}}}),
            &ev
        ));
        assert!(!matches(
            &json!({"data": {"additionalDetails": {"bucketName": "app*"}}}),
            &ev
        ));
        assert!(!matches(
            &json!({"eventType": "com.oraclecloud.objectstorage.deleteobject"}),
            &ev
        ));
        assert!(glob("a*b*c", "axxbyyc") && !glob("a*b*c", "acb"));
    }
}
