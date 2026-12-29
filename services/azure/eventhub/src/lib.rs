#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::sas::{current_keys, regenerate_keys, segment_after};
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, seed_child};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::json;
use std::sync::Arc;

const ROOT_RULE: &str = "RootManageSharedAccessKey";

/// Generic ARM CRUD, plus what Event Hubs does around it: a new namespace gets its default
/// network rule set and root authorization rule, authorization rules list keys, an event hub
/// lists its partitions and `$Default` consumer group, and deleting a parent deletes its
/// children.
pub struct EventHub {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(EventHub {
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

// One change at a time: a handler reads records, changes them and writes them back.
static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[async_trait::async_trait]
impl ServiceFacade for EventHub {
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
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if meta.name.ends_with("_ListKeys") || meta.name.ends_with("_RegenerateKeys") {
            let rule_id = match id.rsplit_once('/') {
                Some((head, tail))
                    if tail.eq_ignore_ascii_case("listkeys")
                        || tail.eq_ignore_ascii_case("regeneratekeys") =>
                {
                    head
                }
                _ => id.as_str(),
            };
            if engine
                .get(sb, "authorization_rule", &rule_id.to_ascii_lowercase())
                .is_none()
            {
                return Err(CloudError::not_found(format!(
                    "The authorization rule '{}' could not be found.",
                    rule_id.rsplit('/').next().unwrap_or_default()
                ))
                .with_code("NotFound"));
            }
            let keys = if meta.name.ends_with("_RegenerateKeys") {
                regenerate_keys(engine, sb, rule_id, &["eventhubs"], &input.body)?
            } else {
                current_keys(engine, sb, rule_id, &["eventhubs"])
            };
            return Ok(OpOutput::json(keys));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("eventhub", meta.name))?;
        // The log and the partition ID list are built from this number; 1024 is the most a
        // dedicated cluster allows.
        if binding.resource == "eventhub"
            && input.body["properties"]["partitionCount"]
                .as_u64()
                .is_some_and(|n| n > 1024)
        {
            return Err(CloudError::invalid(
                "The value of partitionCount must be at most 1024.",
            ));
        }
        let mut out = self.generic.serve_now(ctx, meta, input)?;
        match (binding.resource, binding.verb) {
            ("namespace", CrudVerb::Upsert) => {
                let name = id.rsplit('/').next().unwrap_or_default();
                let key = id.to_ascii_lowercase();
                if let Some(rec) = engine.get(sb, "namespace", &key) {
                    let mut body = rec.body.clone();
                    body["properties"]["serviceBusEndpoint"] =
                        json!(format!("https://{name}.servicebus.windows.net:443/"));
                    body["properties"]["metricId"] = json!(format!(
                        "{}:{name}",
                        segment_after(&id, "subscriptions").unwrap_or_default()
                    ));
                    let now = rec
                        .updated
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default();
                    body["properties"]["updatedAt"] = json!(now);
                    if body["properties"]["createdAt"].is_null() {
                        body["properties"]["createdAt"] = json!(now);
                    }
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
                if out.status == 201 {
                    seed_child(
                        engine,
                        sb,
                        "network_rule_set",
                        &id,
                        "networkRuleSets/default",
                        json!({"properties": {"defaultAction": "Allow",
                            "publicNetworkAccess": "Enabled", "trustedServiceAccessEnabled": false,
                            "ipRules": [], "virtualNetworkRules": []}}),
                    )?;
                    seed_child(
                        engine,
                        sb,
                        "authorization_rule",
                        &id,
                        &format!("AuthorizationRules/{ROOT_RULE}"),
                        json!({"properties": {"rights": ["Listen", "Manage", "Send"]}}),
                    )?;
                }
            }
            ("eventhub", CrudVerb::Upsert) => {
                if let Some(rec) = engine.get(sb, "eventhub", &id.to_ascii_lowercase()) {
                    let mut body = rec.body.clone();
                    let n = body["properties"]["partitionCount"].as_u64().unwrap_or(4);
                    body["properties"]["partitionIds"] =
                        json!((0..n).map(|i| i.to_string()).collect::<Vec<_>>());
                    let rec = engine.replace(sb, rec, body)?;
                    out.body = Body::Json(rec.body);
                }
                if engine
                    .get(
                        sb,
                        "consumer_group",
                        &format!("{id}/consumergroups/$default").to_ascii_lowercase(),
                    )
                    .is_none()
                {
                    seed_child(
                        engine,
                        sb,
                        "consumer_group",
                        &id,
                        "consumergroups/$Default",
                        json!({"properties": {}}),
                    )?;
                }
            }
            (_, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
