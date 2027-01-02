//! The rows of the two tables: what the ARM services hold, one record per resource.

use crate::query::{Column, Table, Type};
use mcle_cloud_azure::{DEFAULT_SUBSCRIPTION, DEFAULT_TENANT};
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CrudRecord, Host, LroState, SandboxId};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const COLUMNS: [(&str, Type); 16] = [
    ("id", Type::String),
    ("name", Type::String),
    ("type", Type::String),
    ("tenantId", Type::String),
    ("kind", Type::String),
    ("location", Type::String),
    ("resourceGroup", Type::String),
    ("subscriptionId", Type::String),
    ("managedBy", Type::String),
    ("sku", Type::Dynamic),
    ("plan", Type::Dynamic),
    ("properties", Type::Dynamic),
    ("tags", Type::Dynamic),
    ("identity", Type::Dynamic),
    ("zones", Type::Dynamic),
    ("extendedLocation", Type::Dynamic),
];

/// Members that hold credentials: no read returns them, so neither does a query.
const SECRETS: [&str; 20] = [
    "password",
    "adminPassword",
    "administratorLoginPassword",
    "sqlAdministratorLoginPassword",
    "secureValue",
    "customData",
    "protectedSettings",
    "clientSecret",
    "sharedKey",
    "primaryKey",
    "secondaryKey",
    "primaryMasterKey",
    "validationKey",
    "decryptionKey",
    "connectionString",
    "connectionStrings",
    "appSettings",
    "accessKey",
    "accessKeys",
    "storageAccountAccessKey",
];

pub struct Row {
    /// The resource's ARM id, as its record spells it.
    pub id: String,
    /// The internal operation that asks whether a caller may read it.
    pub check: &'static str,
    values: Vec<Value>,
}

pub fn table(rows: Vec<Row>) -> Table {
    Table {
        columns: COLUMNS
            .iter()
            .map(|(name, ty)| Column {
                name: (*name).into(),
                ty: *ty,
            })
            .collect(),
        rows: rows.into_iter().map(|r| r.values).collect(),
        limited: false,
    }
}

fn redact(v: &mut Value, in_secrets: bool) {
    match v {
        Value::Object(o) => {
            o.retain(|k, _| !SECRETS.iter().any(|s| s.eq_ignore_ascii_case(k)));
            if in_secrets || o.get("secret") == Some(&Value::Bool(true)) {
                o.remove("value");
            }
            for (k, v) in o.iter_mut() {
                redact(v, k.eq_ignore_ascii_case("secrets"));
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|v| redact(v, in_secrets)),
        _ => {}
    }
}

fn row(check: &'static str, body: &Value, ty: String, sub: &str, group: &str) -> Row {
    let id = body["id"].as_str().unwrap_or_default().to_string();
    let values = COLUMNS
        .iter()
        .map(|(name, column)| match *name {
            "type" => json!(ty),
            "tenantId" => json!(DEFAULT_TENANT),
            "resourceGroup" => json!(group.to_ascii_lowercase()),
            "subscriptionId" => json!(sub),
            "location" => json!(body["location"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
                .replace(' ', "")),
            _ if *column == Type::String => json!(body[*name].as_str().unwrap_or_default()),
            _ => {
                let mut v = body[*name].clone();
                redact(&mut v, false);
                if let Some(o) = v.as_object_mut() {
                    // Members the services keep for themselves.
                    if *name == "properties" {
                        o.retain(|k, _| !k.starts_with('_'));
                    }
                }
                v
            }
        })
        .collect();
    Row { id, check, values }
}

/// Where a record sits if it is a resource: `(subscription, group)` of
/// `/subscriptions/s/resourceGroups/g/providers/ns/type/name[/type/name]`.
fn placement(id: &str) -> Option<(&str, &str)> {
    let s: Vec<&str> = id.split('/').collect();
    let resource = s.len() >= 9
        && s.len() % 2 == 1
        && s[1].eq_ignore_ascii_case("subscriptions")
        && s[3].eq_ignore_ascii_case("resourceGroups")
        && s[5].eq_ignore_ascii_case("providers");
    resource.then(|| (s[2], s[4]))
}

fn own_id(rec: &CrudRecord) -> Option<&str> {
    rec.body["id"]
        .as_str()
        .filter(|id| id.eq_ignore_ascii_case(&rec.id))
}

fn provisioning(host: &Host, sb: &SandboxId, body: &Value) -> &'static str {
    let op = body["_mcle"]["lro"]
        .as_str()
        .and_then(|id| host.lro.get(sb, id));
    match op.map(|o| o.state) {
        None | Some(LroState::Succeeded) => "Succeeded",
        Some(LroState::Failed) => "Failed",
        Some(LroState::Cancelled) => "Canceled",
        Some(_) => "Updating",
    }
}

pub fn rows(
    engine: &CrudEngine,
    host: &Host,
    sb: &SandboxId,
    table: &str,
    subscriptions: &[String],
) -> Vec<Row> {
    let records = engine.list_all_with_id_prefix(sb, "/subscriptions/");
    let wanted = |sub: &str| {
        subscriptions.is_empty() || subscriptions.iter().any(|s| s.eq_ignore_ascii_case(sub))
    };
    let groups = records
        .iter()
        .filter(|r| r.resource_type == "resourcegroup");
    let mut out = BTreeMap::new();
    if table == "ResourceContainers" {
        let mut subs = BTreeSet::from([DEFAULT_SUBSCRIPTION.to_string()]);
        for g in groups {
            let Some(id) = own_id(g) else { continue };
            let s: Vec<&str> = id.split('/').collect();
            let (Some(sub), Some(name)) = (s.get(2), s.get(4)) else {
                continue;
            };
            subs.insert(sub.to_ascii_lowercase());
            if !wanted(sub) {
                continue;
            }
            let mut body = g.body.clone();
            body["properties"] = json!({"provisioningState": provisioning(host, sb, &g.body)});
            out.insert(
                g.id.clone(),
                row(
                    "McleCheckReadGroup",
                    &body,
                    "microsoft.resources/subscriptions/resourcegroups".into(),
                    sub,
                    name,
                ),
            );
        }
        for sub in subs.iter().filter(|s| wanted(s)) {
            let body = json!({"id": format!("/subscriptions/{sub}"), "name": "MCLE",
                "properties": {"state": "Enabled"}});
            out.insert(
                format!("/subscriptions/{sub}"),
                row(
                    "McleCheckReadSubscription",
                    &body,
                    "microsoft.resources/subscriptions".into(),
                    sub,
                    "",
                ),
            );
        }
        return out.into_values().collect();
    }
    // The compute service keeps a machine's power state beside it and reports it on reads.
    let power: BTreeMap<&str, &str> = records
        .iter()
        .filter_map(|r| Some((r.id.strip_suffix("/power")?, r.body["state"].as_str()?)))
        .collect();
    for r in &records {
        let Some(id) = own_id(r) else { continue };
        let Some((sub, group)) = placement(id) else {
            continue;
        };
        // Tracked resources have a location; the proxy resources under them do not.
        let (Some(ty), true) = (r.body["type"].as_str(), r.body["location"].is_string()) else {
            continue;
        };
        if !wanted(sub) {
            continue;
        }
        let ty = ty.to_ascii_lowercase();
        // Scale set instances are not in the `Resources` table.
        if ty == "microsoft.compute/virtualmachinescalesets/virtualmachines" {
            continue;
        }
        let mut body = r.body.clone();
        if !body["properties"].is_object() {
            body["properties"] = json!({});
        }
        if r.resource_type == mcle_cloud_azure::shaper::GENERIC_RESOURCE {
            body["properties"]["provisioningState"] = json!(provisioning(host, sb, &r.body));
        }
        if ty == "microsoft.compute/virtualmachines" {
            let state = power.get(r.id.as_str()).copied().unwrap_or("running");
            body["properties"]["extended"]["instanceView"]["powerState"] =
                json!({"code": format!("PowerState/{state}")});
        }
        out.insert(
            r.id.clone(),
            row("McleCheckReadResource", &body, ty, sub, group),
        );
    }
    out.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_removed() {
        let mut v = json!({"osProfile": {"adminUsername": "a", "adminPassword": "p"},
            "configuration": {"secrets": [{"name": "s", "value": "x"}]},
            "named": {"secret": true, "value": "y"}, "plain": {"value": 1}});
        redact(&mut v, false);
        assert_eq!(
            v,
            json!({"osProfile": {"adminUsername": "a"},
                "configuration": {"secrets": [{"name": "s"}]},
                "named": {"secret": true}, "plain": {"value": 1}})
        );
    }

    #[test]
    fn what_counts_as_a_resource() {
        let base = "/subscriptions/s/resourceGroups/g/providers/N/t";
        assert_eq!(placement(&format!("{base}/a")), Some(("s", "g")));
        assert_eq!(placement(&format!("{base}/a/c/b")), Some(("s", "g")));
        assert_eq!(placement(&format!("{base}/a/c")), None);
        assert_eq!(placement("/subscriptions/s/resourceGroups/g"), None);
    }
}
