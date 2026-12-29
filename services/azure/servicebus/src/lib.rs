#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use mcle_cloud_azure::global_names;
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

/// Generic ARM CRUD, plus what Service Bus does around it: a new namespace gets its default
/// network rule set and root authorization rule, authorization rules list keys, and
/// deleting a parent deletes its children.
pub struct ServiceBus {
    generic: GenericCrudFacade,
}

pub fn facade(host: &Host, adapter: &dyn CloudAdapter) -> Arc<dyn ServiceFacade> {
    let shaper = adapter
        .crud_shaper(gen::MANIFEST.protocol)
        .unwrap_or_else(|| Arc::new(NoShaper));
    Arc::new(ServiceBus {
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
impl ServiceFacade for ServiceBus {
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
        if meta.name == "Namespaces_CheckNameAvailability" {
            let name = input.body["name"].as_str().unwrap_or_default();
            let valid = global_names::valid_label(name, 6, 50, true)
                && !name.ends_with("-sb")
                && !name.ends_with("-mgmt");
            let kind = "Microsoft.ServiceBus/namespaces";
            let (reason, message) = if !valid {
                ("InvalidName", "The namespace name is not valid.")
            } else if !global_names::available(engine, sb, kind, name) {
                ("NameInUse", "The namespace name is already in use.")
            } else {
                ("None", "")
            };
            return Ok(OpOutput::json(json!({
                "nameAvailable": reason == "None", "reason": reason, "message": message,
            })));
        }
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
                regenerate_keys(engine, sb, rule_id, &["queues", "topics"], &input.body)?
            } else {
                current_keys(engine, sb, rule_id, &["queues", "topics"])
            };
            return Ok(OpOutput::json(keys));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("servicebus", meta.name))?;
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
            ("subscription", CrudVerb::Upsert) => {
                // Only client-affine subscriptions report `clientAffineProperties`.
                if let Some(rec) = engine.get(sb, "subscription", &id.to_ascii_lowercase()) {
                    if rec.body["properties"]["isClientAffine"] != json!(true) {
                        let mut body = rec.body.clone();
                        if let Some(p) = body["properties"].as_object_mut() {
                            p.remove("clientAffineProperties");
                        }
                        let rec = engine.replace(sb, rec, body)?;
                        out.body = Body::Json(rec.body);
                    }
                }
            }
            (_, CrudVerb::Delete) => delete_descendants(engine, sb, &id),
            _ => {}
        }
        Ok(out)
    }
}
