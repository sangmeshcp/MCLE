#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Generic ARM CRUD for topics, domains and event subscriptions. A topic or domain gets its
/// publishing endpoint and access keys; `eventgriddata` delivers what is published to it.
pub struct EventGrid {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(EventGrid {
        generic: GenericCrudFacade::new(
            host,
            &gen::MANIFEST,
            &gen::ROUTES,
            &gen::OPS,
            &gen::CRUD_RESOURCES,
            shaper,
        ),
    })
}

fn not_found(what: &str, id: &str) -> CloudError {
    CloudError::not_found(format!(
        "The {what} '{}' could not be found.",
        id.rsplit('/').next().unwrap_or_default()
    ))
    .with_code("ResourceNotFound")
}

/// ARM answers with a webhook's base URL only; `getFullUrl` returns the whole one.
fn hide_url(v: &mut Value) {
    if let Some(items) = v.get_mut("value").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(hide_url);
    }
    let dest = v
        .get_mut("properties")
        .and_then(|p| p.get_mut("destination"))
        .and_then(|d| d.get_mut("properties"))
        .and_then(Value::as_object_mut);
    if let Some(p) = dest {
        p.remove("endpointUrl");
    }
}

const TOPIC: &str = "eg_topic";
const SYSTEM_TOPIC: &str = "eg_system_topic";
const DOMAIN: &str = "eg_domain";
const DOMAIN_TOPIC: &str = "eg_domain_topic";
const PROVIDER_SEGMENT: &str = "/providers/microsoft.eventgrid";

/// The event subscription `id` as it is stored. `/{scope}/providers/Microsoft.EventGrid/
/// eventSubscriptions/{name}` on a topic or domain is the subscription of that topic or
/// domain; on any other resource it stays as it is.
fn stored_id(id: &str) -> Result<(String, &'static str), CloudError> {
    let lower = id.to_ascii_lowercase();
    let marker = format!("{PROVIDER_SEGMENT}/eventsubscriptions/");
    let Some(at) = lower.rfind(&marker) else {
        return Ok((id.to_string(), "eg_event_subscription"));
    };
    let (scope, rest) = (&id[..at], &id[at + PROVIDER_SEGMENT.len()..]);
    let segments: Vec<&str> = lower[..at].split('/').collect();
    Ok(match segments.as_slice() {
        [.., "providers", "microsoft.eventgrid", "systemtopics", _] => {
            (format!("{scope}{rest}"), "eg_system_topic_subscription")
        }
        [.., "providers", "microsoft.eventgrid", "topics" | "domains", _]
        | [.., "providers", "microsoft.eventgrid", "domains", _, "topics", _] => {
            (format!("{scope}{rest}"), "eg_event_subscription")
        }
        s if s.contains(&"providers") => (id.to_string(), "eg_event_subscription"),
        _ => {
            return Err(CloudError::not_implemented(
                "eventgrid",
                "event subscriptions of a subscription or resource group",
            ))
        }
    })
}

impl EventGrid {
    /// A subscription to a domain topic makes the topic if the domain has none of that name.
    fn domain_topic(&self, ctx: &RequestContext, id: &str) -> Result<(), CloudError> {
        let lower = id.to_ascii_lowercase();
        let Some(end) = lower.find("/eventsubscriptions/") else {
            return Ok(());
        };
        let topic = &id[..end];
        let segments: Vec<&str> = lower[..end].split('/').collect();
        let [.., "domains", _, "topics", _] = segments.as_slice() else {
            return Ok(());
        };
        let (domain, name) = topic.rsplit_once('/').unwrap_or_default();
        let domain = domain.rsplit_once('/').map_or("", |(d, _)| d);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        engine
            .get(sb, DOMAIN, &domain.to_ascii_lowercase())
            .ok_or_else(|| not_found("domain", domain))?;
        if engine
            .get(sb, DOMAIN_TOPIC, &topic.to_ascii_lowercase())
            .is_none()
        {
            let target = CrudTarget {
                id: topic.to_ascii_lowercase(),
                name: name.to_string(),
                parent: format!("{}/", domain.to_ascii_lowercase()),
            };
            let body = json!({"id": topic, "name": name,
                "type": "Microsoft.EventGrid/domains/topics",
                "properties": {"provisioningState": "Succeeded"}});
            engine.create(sb, DOMAIN_TOPIC, &target, body)?;
        }
        Ok(())
    }

    fn custom(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let parent = id.rsplit_once('/').map_or(id.as_str(), |(p, _)| p);
        if op.ends_with("_GetFullUrl") || op.ends_with("_GetDeliveryAttributes") {
            let (parent, mut kind) = stored_id(parent)?;
            if op.starts_with("SystemTopic") {
                kind = "eg_system_topic_subscription";
            }
            let rec = engine
                .get(sb, kind, &parent.to_ascii_lowercase())
                .ok_or_else(|| not_found("event subscription", &parent))?;
            if op.ends_with("_GetDeliveryAttributes") {
                return Ok(json!({"value": []}));
            }
            let url = &rec.body["properties"]["destination"]["properties"]["endpointUrl"];
            return Ok(json!({"endpointUrl": url}));
        }
        match op {
            "Topics_ListSharedAccessKeys"
            | "Topics_RegenerateKey"
            | "Domains_ListSharedAccessKeys"
            | "Domains_RegenerateKey" => {
                let kind = if op.starts_with("Domains") {
                    DOMAIN
                } else {
                    TOPIC
                };
                engine
                    .get(sb, kind, &parent.to_ascii_lowercase())
                    .ok_or_else(|| not_found("topic", parent))?;
                Ok(json!({"key1": key(parent, 1), "key2": key(parent, 2)}))
            }
            _ => Err(CloudError::not_implemented("eventgrid", op)),
        }
    }
}

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for EventGrid {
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
        let _turn = TURN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &input).map(OpOutput::json);
        };
        let mut input = input;
        let mut id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let verb = binding.verb;
        let mut ty = binding.resource;
        if meta.name.starts_with("EventSubscriptions_") {
            let (stored, kind) = stored_id(&id)?;
            input.path = stored.clone();
            (id, ty) = (stored, kind);
        }
        if verb == CrudVerb::Upsert {
            self.domain_topic(ctx, &id)?;
        }
        // A domain topic is created with no body.
        if ty == DOMAIN_TOPIC && input.body.is_null() {
            input.body = json!({});
        }
        // Subscription update parameters are the properties themselves.
        let sub_update =
            verb == CrudVerb::Update && !matches!(binding.resource, TOPIC | SYSTEM_TOPIC | DOMAIN);
        if sub_update && input.method.eq_ignore_ascii_case("PATCH") {
            input.body = json!({"properties": input.body});
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        if verb == CrudVerb::Delete {
            delete_descendants(engine, sb, &id);
            return Ok(out);
        }
        if !matches!(verb, CrudVerb::Upsert | CrudVerb::Update) {
            if let Body::Json(v) = &mut out.body {
                // A domain's own subscriptions are not those of its topics.
                if let (CrudVerb::List, Some(items)) =
                    (verb, v.get_mut("value").and_then(Value::as_array_mut))
                {
                    let own = format!("{}/", id.to_ascii_lowercase());
                    items.retain(|item| {
                        ty != "eg_event_subscription"
                            || item["id"]
                                .as_str()
                                .is_none_or(|i| i.to_ascii_lowercase().starts_with(&own))
                    });
                }
                hide_url(v);
            }
            return Ok(out);
        }
        let Some(rec) = engine.get(sb, ty, &id.to_ascii_lowercase()) else {
            return Ok(out);
        };
        let mut body = rec.body.clone();
        if ty == TOPIC || ty == DOMAIN {
            let name = id.rsplit('/').next().unwrap_or_default();
            let location = body["location"].as_str().unwrap_or("eastus").to_string();
            body["properties"]["endpoint"] = json!(format!(
                "https://{name}.{location}-1.eventgrid.azure.net/api/events"
            ));
            body["properties"]["metricResourceId"] = json!(rec.id.clone());
        } else if ty != SYSTEM_TOPIC && ty != DOMAIN_TOPIC {
            let dest = &mut body["properties"]["destination"]["properties"];
            if let Some(url) = dest["endpointUrl"].as_str() {
                let base = url.split('?').next().unwrap_or(url).to_string();
                dest["endpointBaseUrl"] = json!(base);
            }
            body["properties"]["topic"] = json!(id
                .rsplit_once("/eventSubscriptions/")
                .or_else(|| id.rsplit_once("/eventsubscriptions/"))
                .map_or("", |(t, _)| {
                    t.strip_suffix("/providers/Microsoft.EventGrid")
                        .unwrap_or(t)
                }));
        }
        let rec = engine.replace(sb, rec, body)?;
        let mut shown = rec.body;
        hide_url(&mut shown);
        out.body = Body::Json(shown);
        Ok(out)
    }
}
