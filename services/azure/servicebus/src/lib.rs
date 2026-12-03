#![forbid(unsafe_code)]

#[path = "../gen/mod.rs"]
pub mod gen;

use base64::Engine as _;
use mcle_cloud_azure::shaper::{arm_id, delete_descendants, seed_child};
use mcle_engine_crud::{GenericCrudFacade, NoShaper};
use mcle_sdk::{
    Body, CloudAdapter, CloudError, CrudVerb, Host, OpId, OpInput, OpMeta, OpOutput,
    RequestContext, RouteTable, ServiceFacade, ServiceManifest,
};
use serde_json::{json, Value};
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

/// A stable 32-byte key per authorization rule and slot, base64-encoded.
fn key(rule_id: &str, slot: u8) -> String {
    let mut out = Vec::with_capacity(32);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(slot);
    for round in 0..4u8 {
        for b in rule_id.to_ascii_lowercase().bytes().chain([round, slot]) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out.extend_from_slice(&h.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(out)
}

/// Segment after `name` in an ARM id (`namespaces` → the namespace name).
fn segment_after<'a>(id: &'a str, name: &str) -> Option<&'a str> {
    let segs: Vec<&str> = id.split('/').collect();
    let i = segs.iter().position(|s| s.eq_ignore_ascii_case(name))?;
    segs.get(i + 1).copied()
}

fn list_keys(rule_id: &str) -> Value {
    let ns = segment_after(rule_id, "namespaces").unwrap_or_default();
    let rule = rule_id.rsplit('/').next().unwrap_or_default();
    let entity = segment_after(rule_id, "queues").or_else(|| segment_after(rule_id, "topics"));
    let (k1, k2) = (key(rule_id, 1), key(rule_id, 2));
    let conn = |k: &str| {
        let mut s = format!(
            "Endpoint=sb://{ns}.servicebus.windows.net/;SharedAccessKeyName={rule};SharedAccessKey={k}"
        );
        if let Some(e) = entity {
            s.push_str(&format!(";EntityPath={e}"));
        }
        s
    };
    json!({
        "primaryConnectionString": conn(&k1),
        "secondaryConnectionString": conn(&k2),
        "primaryKey": k1,
        "secondaryKey": k2,
        "keyName": rule,
    })
}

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
        let meta = gen::OPS
            .get(op.0 as usize)
            .ok_or_else(|| CloudError::internal("unknown op id"))?;
        let id = arm_id(&input.path);
        let engine = self.generic.engine();
        let sb = &ctx.sandbox;
        if meta.name.ends_with("_ListKeys") {
            let rule_id = id
                .trim_end_matches("/listKeys")
                .trim_end_matches("/listkeys");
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
            return Ok(OpOutput::json(list_keys(rule_id)));
        }
        let binding = meta
            .crud
            .ok_or_else(|| CloudError::not_implemented("servicebus", meta.name))?;
        let mut out = self.generic.serve(ctx, meta, input).await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_and_distinct() {
        let r = "/subscriptions/s/resourceGroups/rg/providers/Microsoft.ServiceBus/namespaces/n/AuthorizationRules/a";
        assert_eq!(key(r, 1), key(&r.to_uppercase(), 1));
        assert_ne!(key(r, 1), key(r, 2));
        assert_eq!(key(r, 1).len(), 44);
        let q = r.replace("/AuthorizationRules", "/queues/q/authorizationRules");
        assert!(list_keys(&q)["primaryConnectionString"]
            .as_str()
            .unwrap()
            .ends_with(";EntityPath=q"));
    }
}
