#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

mod extras;
mod topics;

use mcle_cloud_ibm::access::not_found;
use mcle_cloud_ibm::records::{self, conflict, Kind, Records};
use mcle_engine_pubsub::Pusher;
use mcle_sdk::SandboxId;
use mcle_sdk::{
    CloudAdapter, CloudError, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext, RouteTable,
    ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) static DESTINATION: Kind = Kind::new("en.destination", "Destination");

const TYPES: [&str; 10] = [
    "webhook",
    "slack",
    "smtp_custom",
    "ibmcf",
    "ibmce",
    "ibmcos",
    "msteams",
    "pagerduty",
    "servicenow",
    "event_streams",
];

/// Destinations, sources, topics and subscriptions are records; notifications are routed
/// through topic rules to webhook destinations.
pub struct EventNotifications {
    records: Records,
    pusher: Pusher,
    host: Host,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    Arc::new(EventNotifications {
        records: Records::new(host),
        pusher: Pusher::new(host, "eventnotifications"),
        host: host.clone(),
    })
}

pub(crate) fn bad(msg: impl Into<String>) -> CloudError {
    records::invalid(msg).with_code("bad_request")
}

pub(crate) fn view(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(m) = v.as_object_mut() {
        m.retain(|k, _| !k.starts_with('_'));
    }
    v
}

/// A boolean sent as JSON or as a form field (`"true"`).
fn flag(v: &Value) -> bool {
    v.as_bool().unwrap_or_else(|| v.as_str() == Some("true"))
}

fn check_config(ty: &str, config: &Value) -> Result<(), CloudError> {
    let params = &config["params"];
    if ty == "webhook" {
        let url = params["url"].as_str().unwrap_or_default();
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(bad("config.params.url must be an http or https URL"));
        }
        if !matches!(params["verb"].as_str(), Some("get" | "post")) {
            return Err(bad("config.params.verb must be get or post"));
        }
    }
    Ok(())
}

impl EventNotifications {
    fn handle(
        &self,
        ctx: &RequestContext,
        input: &OpInput,
        guid: &str,
        op: &str,
    ) -> Result<OpOutput, CloudError> {
        let id = input.param("id").unwrap_or_default();
        let key = format!("{guid}/{id}");
        let body = &input.body;
        match op {
            "list_destinations" => {
                let ds: Vec<Value> = self
                    .records
                    .children(ctx, &DESTINATION, "/_instance", guid)
                    .iter()
                    .map(view)
                    .collect();
                Ok(OpOutput::json(
                    json!({"total_count": ds.len(), "offset": 0, "limit": 10, "destinations": ds}),
                ))
            }
            "create_destination" => {
                let name = body["name"]
                    .as_str()
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| bad("name is required"))?;
                let ty = body["type"]
                    .as_str()
                    .filter(|t| TYPES.contains(t))
                    .ok_or_else(|| bad("type is invalid"))?;
                let config = body.get("config").cloned().unwrap_or(json!({}));
                check_config(ty, &config)?;
                if self
                    .records
                    .children(ctx, &DESTINATION, "/_instance", guid)
                    .iter()
                    .any(|d| d["name"] == name)
                {
                    return Err(
                        conflict(format!("A destination named {name} already exists"))
                            .with_code("destination_conflict"),
                    );
                }
                let id = self.records.uuid();
                let now = self.records.now();
                let d = json!({
                    "id": id, "name": name, "type": ty, "config": config,
                    "description": body["description"].as_str().unwrap_or_default(),
                    "collect_failed_events": flag(&body["collect_failed_events"]),
                    "created_at": now, "updated_at": now, "subscription_count": 0, "subscription_names": [],
                    "_instance": guid,
                });
                self.records
                    .create(ctx, &DESTINATION, &format!("{guid}/{id}"), d.clone())?;
                Ok(OpOutput::json_status(201, view(&d)))
            }
            "get_destination" => Ok(OpOutput::json(view(&self.records.get(
                ctx,
                &DESTINATION,
                &key,
            )?))),
            "update_destination" => {
                let cur = self.records.get(ctx, &DESTINATION, &key)?;
                if let Some(c) = body.get("config").filter(|c| !c.is_null()) {
                    check_config(cur["type"].as_str().unwrap_or_default(), c)?;
                }
                let now = self.records.now();
                let (d, ()) = self.records.modify(ctx, &DESTINATION, &key, |d| {
                    for k in ["name", "description", "collect_failed_events", "config"] {
                        if let Some(v) = body.get(k).filter(|v| !v.is_null()) {
                            d[k] = if k == "collect_failed_events" {
                                json!(flag(v))
                            } else {
                                v.clone()
                            };
                        }
                    }
                    d["updated_at"] = json!(now);
                    Ok(())
                })?;
                Ok(OpOutput::json(view(&d)))
            }
            "delete_destination" => {
                self.records.delete(ctx, &DESTINATION, &key)?;
                Ok(OpOutput::empty(204))
            }
            "test_destination" => {
                let d = self.records.get(ctx, &DESTINATION, &key)?;
                let id = self.records.uuid();
                let event = json!({
                    "specversion": "1.0",
                    "id": id,
                    "type": "com.ibm.cloud.event-notifications.test",
                    "source": format!("{guid}/test"),
                    "data": {"message": "Test notification", "destination_id": d["id"]},
                });
                self.push_webhook(ctx, &d, event.to_string());
                Ok(OpOutput::json_status(
                    202,
                    json!({"status": "accepted", "notification_id": id}),
                ))
            }
            o if o.ends_with("_template")
                || o.ends_with("_templates")
                || o.contains("integration")
                || o.contains("smtp") =>
            {
                self.extras(ctx, input, guid, op)
            }
            _ => self.messaging(ctx, input, guid, op),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for EventNotifications {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let guid = input.param("instance_id").unwrap_or_default().to_string();
        self.records
            .instance(ctx, "event-notifications", &guid)
            .ok_or_else(|| not_found("Event Notifications instance", &guid))?;
        self.handle(ctx, &input, &guid, meta.name)
    }
}
