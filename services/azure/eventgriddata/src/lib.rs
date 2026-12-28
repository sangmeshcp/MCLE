#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_engine_crud::CrudEngine;
use mcle_engine_pubsub::{Push, Pusher, Retry};
use mcle_engine_queue::{NewMessage, QueueEngine};
use mcle_sdk::{
    CloudAdapter, CloudError, CrudRecord, Host, OpId, OpInput, OpMeta, OpOutput, RequestContext,
    RouteTable, SandboxId, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Publishing to `<topic>.<region>-1.eventgrid.azure.net/api/events`: events are matched
/// against the topic's event subscriptions and delivered to webhooks and storage queues.
pub struct EventGridData {
    crud: CrudEngine,
    queues: QueueEngine,
    pusher: Pusher,
}

pub fn facade(host: &Host, _adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let f = Arc::new(EventGridData {
        crud: CrudEngine::new(host),
        queues: QueueEngine::new(host),
        pusher: Pusher::new(host, "eventgriddata"),
    });
    // The bus belongs to the host the facade holds, so the facade is held weakly.
    let handler = Arc::downgrade(&f);
    mcle_engine_pubsub::relay::on(
        host,
        "eventgriddata",
        "azure:eventgrid:SystemEvent",
        move |ctx, input| {
            let Some(handler) = handler.upgrade() else {
                return Ok(());
            };
            handler.system_event(&ctx.sandbox, input);
            Ok(())
        },
    );
    f
}

/// An Event Grid schema event as a CloudEvents 1.0 event.
fn to_cloud_event(ev: &Value) -> Value {
    json!({
        "specversion": "1.0",
        "id": ev["id"],
        "source": ev["topic"],
        "subject": ev["subject"],
        "type": ev["eventType"],
        "time": ev["eventTime"],
        "data": ev["data"],
    })
}

fn bad(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg).with_code("BadRequest")
}

fn header<'a>(input: &'a OpInput, name: &str) -> Option<&'a str> {
    input
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The value at an advanced-filter key: `data.a.b`, or a top-level field.
fn field<'a>(ev: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(ev, |v, k| v.get(k))
}

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// One advanced filter; array values match when any element does.
fn advanced(f: &Value, ev: &Value) -> bool {
    let op = f["operatorType"].as_str().unwrap_or_default();
    let got = field(ev, f["key"].as_str().unwrap_or_default());
    match op {
        "IsNullOrUndefined" => return got.is_none_or(Value::is_null),
        "IsNotNull" => return got.is_some_and(|v| !v.is_null()),
        _ => {}
    }
    let Some(got) = got else {
        return op.starts_with("StringNot") || op == "NumberNotIn";
    };
    let items: Vec<&Value> = match got {
        Value::Array(a) => a.iter().collect(),
        v => vec![v],
    };
    let values: Vec<&Value> = f["values"]
        .as_array()
        .map_or_else(Vec::new, |a| a.iter().collect());
    let lower = |v: &Value| text(v).map(|s| s.to_lowercase());
    let strs: Vec<String> = values.iter().filter_map(|v| lower(v)).collect();
    let num = |v: &Value| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    };
    let one = |v: &Value| -> bool {
        let s = lower(v).unwrap_or_default();
        let n = num(v);
        let bound = num(&f["value"]);
        match op {
            "StringIn" => strs.contains(&s),
            "StringNotIn" => !strs.contains(&s),
            "StringBeginsWith" => strs.iter().any(|p| s.starts_with(p.as_str())),
            "StringNotBeginsWith" => !strs.iter().any(|p| s.starts_with(p.as_str())),
            "StringEndsWith" => strs.iter().any(|p| s.ends_with(p.as_str())),
            "StringNotEndsWith" => !strs.iter().any(|p| s.ends_with(p.as_str())),
            "StringContains" => strs.iter().any(|p| s.contains(p.as_str())),
            "StringNotContains" => !strs.iter().any(|p| s.contains(p.as_str())),
            "NumberIn" => n.is_some_and(|n| values.iter().any(|v| num(v) == Some(n))),
            "NumberNotIn" => n.is_none_or(|n| !values.iter().any(|v| num(v) == Some(n))),
            "NumberGreaterThan" => n.zip(bound).is_some_and(|(a, b)| a > b),
            "NumberGreaterThanOrEquals" => n.zip(bound).is_some_and(|(a, b)| a >= b),
            "NumberLessThan" => n.zip(bound).is_some_and(|(a, b)| a < b),
            "NumberLessThanOrEquals" => n.zip(bound).is_some_and(|(a, b)| a <= b),
            "NumberInRange" => n.is_some_and(|n| {
                values.iter().any(|r| {
                    let r: Vec<f64> = r.as_array().into_iter().flatten().filter_map(num).collect();
                    r.len() == 2 && r[0] <= n && n <= r[1]
                })
            }),
            "BoolEquals" => v.as_bool() == f["value"].as_bool(),
            _ => false,
        }
    };
    if op.contains("Not") {
        items.iter().all(|v| one(v))
    } else {
        items.iter().any(|v| one(v))
    }
}

/// Whether an event passes a subscription's filter.
pub fn passes(filter: &Value, ev: &Value) -> bool {
    let ty = ev["eventType"]
        .as_str()
        .or(ev["type"].as_str())
        .unwrap_or_default();
    if let Some(types) = filter["includedEventTypes"]
        .as_array()
        .filter(|t| !t.is_empty())
    {
        if !types
            .iter()
            .any(|t| t.as_str().is_some_and(|t| t.eq_ignore_ascii_case(ty)))
        {
            return false;
        }
    }
    let case = filter["isSubjectCaseSensitive"].as_bool().unwrap_or(false);
    let norm = |s: &str| {
        if case {
            s.to_string()
        } else {
            s.to_lowercase()
        }
    };
    let subject = norm(ev["subject"].as_str().unwrap_or_default());
    let begins = norm(filter["subjectBeginsWith"].as_str().unwrap_or_default());
    let ends = norm(filter["subjectEndsWith"].as_str().unwrap_or_default());
    subject.starts_with(&begins)
        && subject.ends_with(&ends)
        && filter["advancedFilters"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|f| advanced(f, ev))
}

impl EventGridData {
    /// The topic or domain a publishing host names.
    fn target(&self, sb: &SandboxId, name: &str, region: Option<&str>) -> Option<CrudRecord> {
        let find = |kind: &str, collection: &str| {
            let suffix = format!("/{collection}/{}", name.to_ascii_lowercase());
            self.crud.list(sb, kind, "").into_iter().find(|r| {
                r.id.to_ascii_lowercase().ends_with(&suffix)
                    && region.is_none_or(|region| {
                        let at = r.body["location"].as_str().unwrap_or_default();
                        at.replace(' ', "").eq_ignore_ascii_case(region)
                    })
            })
        };
        find("eg_topic", "topics").or_else(|| find("eg_domain", "domains"))
    }

    fn publish(&self, ctx: &RequestContext, input: &OpInput) -> Result<OpOutput, CloudError> {
        let sb = &ctx.sandbox;
        let host = header(input, "host").unwrap_or_default();
        let mut labels = host.split('.');
        let name = labels.next().unwrap_or_default();
        // `<region>-1`, as in the topic's endpoint.
        let region = labels.next().and_then(|l| l.strip_suffix("-1"));
        let topic = self.target(sb, name, region).ok_or_else(|| {
            CloudError::not_found(format!("The topic {name} could not be found."))
                .with_code("NotFound")
        })?;
        let ctype = header(input, "content-type").unwrap_or_default();
        let cloud = ctype.starts_with("application/cloudevents");
        let schema = topic.body["properties"]["inputSchema"]
            .as_str()
            .unwrap_or("EventGridSchema");
        let want_cloud = schema.eq_ignore_ascii_case("CloudEventSchemaV1_0");
        if cloud != want_cloud && !schema.eq_ignore_ascii_case("CustomEventSchema") {
            return Err(bad(format!(
                "This resource is configured to receive event in '{schema}' schema. The JSON received does not conform to the expected schema."
            )));
        }
        let events: Vec<Value> = match &input.body {
            Value::Array(a) => a.clone(),
            v @ Value::Object(_) => vec![v.clone()],
            _ => return Err(bad("The request body must be a JSON array of events.")),
        };
        let required: &[&str] = if cloud {
            &["id", "source", "type", "specversion"]
        } else {
            &["id", "subject", "eventType", "eventTime", "dataVersion"]
        };
        let topic_id = topic.body["id"].as_str().unwrap_or(&topic.id).to_string();
        let domain = topic.id.to_ascii_lowercase().contains("/domains/");
        // Each event with the domain topic it names, empty for a topic's events.
        let mut out = Vec::new();
        for mut ev in events {
            if let Some(f) = required.iter().find(|f| ev[**f].as_str().is_none()) {
                return Err(bad(format!("Required property '{f}' was not set.")));
            }
            let mut named = String::new();
            if domain {
                // A CloudEvent names its domain topic as its source.
                let field = if cloud { "source" } else { "topic" };
                named = ev[field]
                    .as_str()
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| bad("An event published to a domain must name its topic."))?
                    .to_ascii_lowercase();
            }
            if !cloud {
                ev["topic"] = match named.as_str() {
                    "" => json!(topic_id),
                    _ => json!(format!(
                        "{topic_id}/topics/{}",
                        ev["topic"].as_str().unwrap_or_default()
                    )),
                };
                ev["metadataVersion"] = json!("1");
            }
            out.push((named, ev));
        }
        let base = topic.id.to_ascii_lowercase();
        let prefix = format!("{base}/eventsubscriptions/");
        let subs: Vec<CrudRecord> = self
            .crud
            .list(sb, "eg_event_subscription", "")
            .into_iter()
            .filter(|s| s.id.to_ascii_lowercase().starts_with(&format!("{base}/")))
            .collect();
        for s in &subs {
            let id = s.id.to_ascii_lowercase();
            for (_, ev) in out.iter().filter(|(named, e)| {
                (id.starts_with(&prefix)
                    || id.starts_with(&format!("{base}/topics/{named}/eventsubscriptions/")))
                    && passes(&s.body["properties"]["filter"], e)
            }) {
                self.deliver(sb, s, ev, cloud);
            }
        }
        Ok(OpOutput::empty(200))
    }

    /// Delivers an event a service raised about resource `source` to the event subscriptions
    /// of the system topics on that resource.
    fn system_event(&self, sb: &SandboxId, input: &Value) {
        let source = input["source"].as_str().unwrap_or_default();
        let ev = &input["event"];
        // Subscriptions made on the resource itself.
        let scoped = format!("{source}/providers/microsoft.eventgrid/eventsubscriptions/")
            .to_ascii_lowercase();
        for s in self.crud.list(sb, "eg_event_subscription", "") {
            if s.id.to_ascii_lowercase().starts_with(&scoped)
                && passes(&s.body["properties"]["filter"], ev)
            {
                self.deliver_in_schema(sb, &s, ev);
            }
        }
        for topic in self.crud.list(sb, "eg_system_topic", "") {
            let p = &topic.body["properties"];
            if !p["source"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(source))
                || !p["topicType"].as_str().is_some_and(|t| {
                    t.eq_ignore_ascii_case(input["topicType"].as_str().unwrap_or_default())
                })
            {
                continue;
            }
            let prefix = format!("{}/eventsubscriptions/", topic.id.to_ascii_lowercase());
            for s in self.crud.list(sb, "eg_system_topic_subscription", "") {
                if !s.id.to_ascii_lowercase().starts_with(&prefix)
                    || !passes(&s.body["properties"]["filter"], ev)
                {
                    continue;
                }
                self.deliver_in_schema(sb, &s, ev);
            }
        }
    }

    fn deliver_in_schema(&self, sb: &SandboxId, sub: &CrudRecord, ev: &Value) {
        let schema = sub.body["properties"]["eventDeliverySchema"].as_str();
        if schema == Some("CloudEventSchemaV1_0") {
            self.deliver(sb, sub, &to_cloud_event(ev), true);
        } else {
            self.deliver(sb, sub, ev, false);
        }
    }

    /// Webhooks and storage queues are delivered to; other destinations are accepted and
    /// not invoked.
    fn deliver(&self, sb: &SandboxId, sub: &CrudRecord, ev: &Value, cloud: bool) {
        let dest = &sub.body["properties"]["destination"];
        let p = &dest["properties"];
        let name = sub.id.rsplit('/').next().unwrap_or_default().to_string();
        match dest["endpointType"].as_str() {
            Some("WebHook") => {
                let Some(url) = p["endpointUrl"].as_str() else {
                    return;
                };
                let (body, ctype) = if cloud {
                    (
                        ev.to_string(),
                        "application/cloudevents+json; charset=utf-8",
                    )
                } else {
                    (json!([ev]).to_string(), "application/json; charset=utf-8")
                };
                self.pusher.push(
                    sb,
                    Push {
                        method: String::new(),
                        url: url.to_string(),
                        headers: vec![
                            ("content-type".into(), ctype.into()),
                            ("aeg-event-type".into(), "Notification".into()),
                            ("aeg-subscription-name".into(), name.to_uppercase()),
                            ("aeg-delivery-count".into(), "0".into()),
                        ],
                        body,
                    },
                    Retry::default(),
                );
            }
            Some("StorageQueue") => {
                let account = p["resourceId"]
                    .as_str()
                    .and_then(|r| r.rsplit('/').next())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let queue = p["queueName"].as_str().unwrap_or_default();
                let key = format!("azure-queue/{account}/{queue}");
                if !self.queues.exists(sb, &key) {
                    return;
                }
                let ttl = p["queueMessageTimeToLiveInSeconds"]
                    .as_i64()
                    .unwrap_or(604_800);
                let _ = self.queues.send(
                    sb,
                    &key,
                    NewMessage {
                        body: ev.to_string(),
                        meta: json!({"ttl": ttl}),
                        delay: None,
                        group: None,
                        dedup: None,
                        id: None,
                    },
                );
            }
            _ => {}
        }
    }
}

#[async_trait::async_trait]
impl ServiceFacade for EventGridData {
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
        match meta.name {
            "PublishEvents" => self.publish(ctx, &input),
            op => Err(CloudError::not_implemented("eventgriddata", op)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_match_types_subjects_and_data() {
        let ev = json!({"eventType": "Order.Created", "subject": "/shop/orders/7",
                        "data": {"total": 120, "region": "EU", "tags": ["a", "b"]}});
        for (f, want) in [
            (json!({}), true),
            (json!({"includedEventTypes": ["order.created"]}), true),
            (json!({"includedEventTypes": ["Order.Paid"]}), false),
            (
                json!({"subjectBeginsWith": "/Shop/", "subjectEndsWith": "/7"}),
                true,
            ),
            (
                json!({"subjectBeginsWith": "/Shop/", "isSubjectCaseSensitive": true}),
                false,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "NumberGreaterThan", "key": "data.total", "value": 100}]}),
                true,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "StringIn", "key": "data.region", "values": ["eu", "us"]}]}),
                true,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "StringContains", "key": "data.tags", "values": ["b"]}]}),
                true,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "StringNotIn", "key": "data.region", "values": ["EU"]}]}),
                false,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "IsNullOrUndefined", "key": "data.missing"}]}),
                true,
            ),
            (
                json!({"advancedFilters": [{"operatorType": "NumberInRange", "key": "data.total", "values": [[100, 200]]}]}),
                true,
            ),
        ] {
            assert_eq!(passes(&f, &ev), want, "{f}");
        }
    }
}
