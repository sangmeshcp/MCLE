#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::key;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// Generic ARM CRUD for topics and their event subscriptions. A topic gets its publishing
/// endpoint and access keys; `eventgriddata` delivers what is published to it.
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

fn subscription_type(op: &str) -> &'static str {
    if op.starts_with("SystemTopic") {
        "eg_system_topic_subscription"
    } else {
        "eg_event_subscription"
    }
}

impl EventGrid {
    fn custom(&self, ctx: &RequestContext, op: &str, input: &OpInput) -> Result<Value, CloudError> {
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let parent = id.rsplit_once('/').map_or(id.as_str(), |(p, _)| p);
        match op {
            "Topics_ListSharedAccessKeys" | "Topics_RegenerateKey" => {
                engine
                    .get(sb, "eg_topic", &parent.to_ascii_lowercase())
                    .ok_or_else(|| not_found("topic", parent))?;
                Ok(json!({"key1": key(parent, 1), "key2": key(parent, 2)}))
            }
            "TopicEventSubscriptions_GetFullUrl" | "SystemTopicEventSubscriptions_GetFullUrl" => {
                let rec = engine
                    .get(sb, subscription_type(op), &parent.to_ascii_lowercase())
                    .ok_or_else(|| not_found("event subscription", parent))?;
                let url = &rec.body["properties"]["destination"]["properties"]["endpointUrl"];
                Ok(json!({"endpointUrl": url}))
            }
            "TopicEventSubscriptions_GetDeliveryAttributes"
            | "SystemTopicEventSubscriptions_GetDeliveryAttributes" => {
                engine
                    .get(sb, subscription_type(op), &parent.to_ascii_lowercase())
                    .ok_or_else(|| not_found("event subscription", parent))?;
                Ok(json!({"value": []}))
            }
            _ => Err(CloudError::not_implemented("eventgrid", op)),
        }
    }
}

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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let Some(binding) = meta.crud else {
            return self.custom(ctx, meta.name, &input).map(OpOutput::json);
        };
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        let verb = binding.verb;
        // Subscription update parameters are the properties themselves, and the API answers 201.
        let sub_update = verb == CrudVerb::Update
            && binding.resource != "eg_topic"
            && binding.resource != "eg_system_topic";
        let mut input = input;
        if sub_update && input.method.eq_ignore_ascii_case("PATCH") {
            input.body = json!({"properties": input.body});
        }
        let mut out = self.generic.serve(ctx, meta, input).await?;
        if sub_update && out.status == 200 {
            out.status = 201;
        }
        if verb == CrudVerb::Delete {
            delete_descendants(engine, sb, &id);
            return Ok(out);
        }
        if !matches!(verb, CrudVerb::Upsert | CrudVerb::Update) {
            if let Body::Json(v) = &mut out.body {
                hide_url(v);
            }
            return Ok(out);
        }
        let ty = binding.resource;
        let Some(rec) = engine.get(sb, ty, &id.to_ascii_lowercase()) else {
            return Ok(out);
        };
        let mut body = rec.body.clone();
        if ty == "eg_topic" {
            let name = id.rsplit('/').next().unwrap_or_default();
            let location = body["location"].as_str().unwrap_or("eastus").to_string();
            body["properties"]["endpoint"] = json!(format!(
                "https://{name}.{location}-1.eventgrid.azure.net/api/events"
            ));
            body["properties"]["metricResourceId"] = json!(rec.id.clone());
        } else if ty != "eg_system_topic" {
            let dest = &mut body["properties"]["destination"]["properties"];
            if let Some(url) = dest["endpointUrl"].as_str() {
                let base = url.split('?').next().unwrap_or(url).to_string();
                dest["endpointBaseUrl"] = json!(base);
            }
            body["properties"]["topic"] = json!(id
                .rsplit_once("/eventSubscriptions/")
                .or_else(|| id.rsplit_once("/eventsubscriptions/"))
                .map_or("", |(t, _)| t));
        }
        let rec = engine.replace(sb, rec, body)?;
        let mut shown = rec.body;
        hide_url(&mut shown);
        out.body = Body::Json(shown);
        Ok(out)
    }
}
