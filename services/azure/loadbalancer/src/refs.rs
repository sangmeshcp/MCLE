//! The read-only back references of a load balancer's children, and the links it holds on
//! public IP addresses and network interfaces.

use crate::rules::{references, referred};
use mcle_cloud_azure::shaper::GENERIC_RESOURCE;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, CrudRecord, SandboxId};
use serde_json::{json, Value};

const BACK: [(&str, &str); 6] = [
    ("frontendIPConfigurations", "loadBalancingRules"),
    ("frontendIPConfigurations", "inboundNatRules"),
    ("frontendIPConfigurations", "outboundRules"),
    ("backendAddressPools", "loadBalancingRules"),
    ("backendAddressPools", "outboundRules"),
    ("probes", "loadBalancingRules"),
];

/// Remove what Azure computes, so a body read and written back stores nothing stale.
pub fn strip(body: &mut Value) {
    let computed = [
        ("frontendIPConfigurations", "inboundNatPools"),
        ("backendAddressPools", "inboundNatRules"),
        ("backendAddressPools", "backendIPConfigurations"),
        ("backendAddressPools", "outboundRule"),
        ("inboundNatRules", "backendIPConfiguration"),
    ];
    for (collection, field) in BACK.into_iter().chain(computed) {
        for item in body["properties"][collection]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if let Some(p) = item["properties"].as_object_mut() {
                p.remove(field);
            }
        }
    }
}

/// Every network interface in the load balancer's subscription.
pub fn interfaces(engine: &CrudEngine, sb: &SandboxId, lb_id: &str) -> Vec<CrudRecord> {
    let subscription = lb_id
        .split('/')
        .take(3)
        .collect::<Vec<_>>()
        .join("/")
        .to_ascii_lowercase();
    engine
        .list_all_with_id_prefix(sb, &format!("{subscription}/"))
        .into_iter()
        .filter(|r| {
            r.resource_type == GENERIC_RESOURCE
                && r.body["type"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case("Microsoft.Network/networkInterfaces"))
        })
        .collect()
}

/// `(ip configuration id, target id)` for every reference a network interface makes.
fn memberships<'a>(nic: &'a Value, field: &'a str) -> impl Iterator<Item = (String, String)> + 'a {
    let id = nic["id"].as_str().unwrap_or_default();
    nic["properties"]["ipConfigurations"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(move |c| {
            let own = format!(
                "{id}/ipConfigurations/{}",
                c["name"].as_str().unwrap_or_default()
            );
            c["properties"][field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["id"].as_str())
                .map(move |t| (own.clone(), t.to_ascii_lowercase()))
        })
}

/// Fill in each child's back references.
pub fn decorate(engine: &CrudEngine, sb: &SandboxId, body: &mut Value) {
    let lb_id = body["id"].as_str().unwrap_or_default().to_string();
    let snapshot = body.clone();
    let items = |c: &str| -> Vec<Value> {
        snapshot["properties"][c]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    for (collection, from) in BACK {
        for (i, item) in items(collection).iter().enumerate() {
            let own = item["id"].as_str().unwrap_or_default().to_ascii_lowercase();
            let used: Vec<Value> = items(from)
                .iter()
                .filter(|other| {
                    references()
                        .iter()
                        .filter(|(f, _, to)| *f == from && *to == collection)
                        .any(|(_, field, _)| {
                            referred(other, field)
                                .iter()
                                .any(|t| t.to_ascii_lowercase() == own)
                        })
                })
                .map(|other| json!({"id": other["id"]}))
                .collect();
            if !used.is_empty() {
                body["properties"][collection][i]["properties"][from] = Value::Array(used);
            }
        }
    }
    let nics = interfaces(engine, sb, &lb_id);
    for (collection, field, back) in [
        (
            "backendAddressPools",
            "loadBalancerBackendAddressPools",
            "backendIPConfigurations",
        ),
        (
            "inboundNatRules",
            "loadBalancerInboundNatRules",
            "backendIPConfiguration",
        ),
    ] {
        for (i, item) in items(collection).iter().enumerate() {
            let own = item["id"].as_str().unwrap_or_default().to_ascii_lowercase();
            let mut members: Vec<Value> = nics
                .iter()
                .flat_map(|n| memberships(&n.body, field).collect::<Vec<_>>())
                .filter(|(_, target)| *target == own)
                .map(|(member, _)| json!({"id": member}))
                .collect();
            if members.is_empty() {
                continue;
            }
            body["properties"][collection][i]["properties"][back] = if back.ends_with('s') {
                Value::Array(members)
            } else {
                members.swap_remove(0)
            };
        }
    }
}

/// Point the public IP addresses of the frontends at them, free those no longer used, and take
/// network interfaces out of children that are gone. `now` is `None` once the balancer is gone.
pub fn link(
    engine: &CrudEngine,
    sb: &SandboxId,
    previous: Option<&Value>,
    now: Option<&Value>,
) -> Result<(), CloudError> {
    let addresses = |body: Option<&Value>| -> Vec<(String, Value)> {
        body.and_then(|b| b["properties"]["frontendIPConfigurations"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|f| {
                let ip = f["properties"]["publicIPAddress"]["id"].as_str()?;
                Some((ip.to_ascii_lowercase(), f["id"].clone()))
            })
            .collect()
    };
    let new = addresses(now);
    let old = addresses(previous);
    let freed = old
        .iter()
        .filter(|(ip, _)| !new.iter().any(|(n, _)| n == ip));
    for (ip, by) in freed
        .map(|(ip, _)| (ip, None))
        .chain(new.iter().map(|(ip, by)| (ip, Some(by))))
    {
        if let Some(rec) = engine.get(sb, GENERIC_RESOURCE, ip) {
            let mut body = rec.body.clone();
            if let Some(p) = body["properties"].as_object_mut() {
                match by {
                    Some(by) => p.insert("ipConfiguration".into(), json!({"id": by})),
                    None => p.remove("ipConfiguration"),
                };
            }
            engine.replace(sb, rec, body)?;
        }
    }

    let children = |body: Option<&Value>| -> Vec<String> {
        ["backendAddressPools", "inboundNatRules"]
            .iter()
            .filter_map(|c| body.and_then(|b| b["properties"][*c].as_array()))
            .flatten()
            .filter_map(|i| i["id"].as_str().map(str::to_ascii_lowercase))
            .collect()
    };
    let kept = children(now);
    let gone: Vec<String> = children(previous)
        .into_iter()
        .filter(|c| !kept.contains(c))
        .collect();
    let Some(lb_id) = previous.and_then(|p| p["id"].as_str()) else {
        return Ok(());
    };
    if gone.is_empty() {
        return Ok(());
    }
    for rec in interfaces(engine, sb, lb_id) {
        let mut body = rec.body.clone();
        let mut changed = false;
        for c in body["properties"]["ipConfigurations"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            for field in [
                "loadBalancerBackendAddressPools",
                "loadBalancerInboundNatRules",
            ] {
                if let Some(refs) = c["properties"][field].as_array_mut() {
                    let before = refs.len();
                    refs.retain(|r| {
                        !r["id"]
                            .as_str()
                            .is_some_and(|t| gone.contains(&t.to_ascii_lowercase()))
                    });
                    changed |= refs.len() != before;
                }
            }
        }
        if changed {
            engine.replace(sb, rec, body)?;
        }
    }
    Ok(())
}
