//! Shared access signature keys for Service Bus and Event Hubs authorization rules.

use base64::Engine as _;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};

/// A stable 32-byte key per authorization rule and slot, base64-encoded.
pub fn key(rule_id: &str, slot: u8) -> String {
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
pub fn segment_after<'a>(id: &'a str, name: &str) -> Option<&'a str> {
    let segs: Vec<&str> = id.split('/').collect();
    let i = segs.iter().position(|s| s.eq_ignore_ascii_case(name))?;
    segs.get(i + 1).copied()
}

/// The `listKeys` response for the rule `rule_id`; `entities` are the path segments that name
/// an entity (`queues`, `topics`, `eventhubs`) whose rules carry `EntityPath`.
pub fn list_keys(rule_id: &str, entities: &[&str]) -> Value {
    let ns = segment_after(rule_id, "namespaces").unwrap_or_default();
    let rule = rule_id.rsplit('/').next().unwrap_or_default();
    let entity = entities.iter().find_map(|e| segment_after(rule_id, e));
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

const ROTATED: &str = "sas_key";

/// `list_keys`, with any key that was regenerated since the rule was made.
pub fn current_keys(
    engine: &CrudEngine,
    sb: &SandboxId,
    rule_id: &str,
    entities: &[&str],
) -> Value {
    let mut out = list_keys(rule_id, entities);
    let Some(rotated) = engine.get(sb, ROTATED, &rotated_id(rule_id)) else {
        return out;
    };
    for (field, connection) in [
        ("primaryKey", "primaryConnectionString"),
        ("secondaryKey", "secondaryConnectionString"),
    ] {
        let (Some(new), Some(old)) = (rotated.body[field].as_str(), out[field].as_str()) else {
            continue;
        };
        let text = out[connection]
            .as_str()
            .unwrap_or_default()
            .replace(old, new);
        out[connection] = json!(text);
        out[field] = json!(new);
    }
    out
}

fn rotated_id(rule_id: &str) -> String {
    format!("{}/sas-keys", rule_id.to_ascii_lowercase())
}

/// `regenerateKeys`: `keyType` names the key to replace, with `key` if one is given.
pub fn regenerate_keys(
    engine: &CrudEngine,
    sb: &SandboxId,
    rule_id: &str,
    entities: &[&str],
    request: &Value,
) -> Result<Value, CloudError> {
    let (field, slot) = match request["keyType"].as_str() {
        Some("PrimaryKey") => ("primaryKey", 1),
        Some("SecondaryKey") => ("secondaryKey", 2),
        _ => {
            return Err(
                CloudError::invalid("keyType must be PrimaryKey or SecondaryKey.")
                    .with_code("BadRequest"),
            )
        }
    };
    let id = rotated_id(rule_id);
    let _keys = engine.lock(sb, ROTATED, &id);
    let stored = engine.get(sb, ROTATED, &id);
    let mut body = stored
        .as_ref()
        .map(|r| r.body.clone())
        .unwrap_or_else(|| json!({}));
    let generation = body["generation"].as_u64().unwrap_or(0) + 1;
    body["generation"] = json!(generation);
    body[field] = match request["key"].as_str().filter(|k| !k.is_empty()) {
        Some(given) => json!(given),
        None => json!(key(&format!("{rule_id}#{generation}"), slot)),
    };
    match stored {
        Some(rec) => {
            engine.replace(sb, rec, body)?;
        }
        None => {
            let target = CrudTarget {
                id,
                name: "sas-keys".into(),
                parent: format!("{}/", rule_id.to_ascii_lowercase()),
            };
            engine.create(sb, ROTATED, &target, body)?;
        }
    }
    Ok(current_keys(engine, sb, rule_id, entities))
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
        let k = list_keys(&q, &["queues"]);
        assert!(k["primaryConnectionString"]
            .as_str()
            .unwrap()
            .ends_with(";EntityPath=q"));
        assert!(list_keys(r, &["queues"])["primaryConnectionString"]
            .as_str()
            .unwrap()
            .starts_with("Endpoint=sb://n.servicebus.windows.net/;SharedAccessKeyName=a;"));
    }
}
