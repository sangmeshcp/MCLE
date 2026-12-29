//! Brings state saved while object ids were version 5 UUIDs up to the version 4 ids that
//! [`crate::tokens::object_id`] now gives.

use crate::tokens::as_version_4;
use mcle_sdk::{Host, SandboxId};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Fields that hold a principal's object id, and the partitions whose own `id` is one.
const FIELDS: [&str; 4] = ["principalId", "principal_id", "resource_id", "objectId"];
const PRINCIPALS: &str = "entra-serviceprincipals";

fn collect(v: &Value, fields: &[&str], found: &mut BTreeMap<String, String>) {
    match v {
        Value::Object(o) => {
            for (name, value) in o {
                if let Some(old) = value.as_str().filter(|_| fields.contains(&name.as_str())) {
                    if Uuid::parse_str(old).is_ok_and(|u| u.get_version_num() == 5) {
                        let old = old.to_ascii_lowercase();
                        found.insert(old.clone(), as_version_4(&old));
                    }
                }
                collect(value, fields, found);
            }
        }
        Value::Array(a) => a.iter().for_each(|v| collect(v, fields, found)),
        _ => {}
    }
}

fn replaced(text: &str, ids: &BTreeMap<String, String>) -> Option<String> {
    let mut changed = false;
    let parts: Vec<&str> = text
        .split('/')
        .map(|part| match ids.get(&part.to_ascii_lowercase()) {
            Some(new) => {
                changed = true;
                new.as_str()
            }
            None => part,
        })
        .collect();
    changed.then(|| parts.join("/"))
}

fn rewrite(v: &mut Value, ids: &BTreeMap<String, String>) -> bool {
    match v {
        Value::String(s) => match replaced(s, ids) {
            Some(new) => {
                *s = new;
                true
            }
            None => false,
        },
        Value::Array(a) => a.iter_mut().fold(false, |c, v| rewrite(v, ids) | c),
        Value::Object(o) => o.values_mut().fold(false, |c, v| rewrite(v, ids) | c),
        _ => false,
    }
}

/// Rewrites every copy of an old object id in `sandboxes`, keys included. Does nothing to state
/// that has none, so it can run each time state is restored.
pub fn upgrade(host: &Host, sandboxes: &[SandboxId]) {
    let parts: Vec<_> = host
        .state
        .export()
        .into_iter()
        .filter(|p| sandboxes.contains(&p.sandbox))
        .collect();
    let mut ids = BTreeMap::new();
    for p in &parts {
        let mut fields = FIELDS.to_vec();
        if p.ns == PRINCIPALS {
            fields.push("id");
        }
        for v in p.entries.values() {
            collect(v, &fields, &mut ids);
        }
    }
    if ids.is_empty() {
        return;
    }
    for p in parts {
        for (key, mut value) in p.entries {
            let new_key = replaced(&key, &ids);
            if !rewrite(&mut value, &ids) && new_key.is_none() {
                continue;
            }
            if new_key.is_some() {
                host.state.delete(&p.ns, &p.sandbox, &key);
            }
            host.state
                .put(&p.ns, &p.sandbox, new_key.as_deref().unwrap_or(&key), value);
        }
    }
}
