//! What a load balancer write must satisfy.

use crate::{subnet_prefix, CHILDREN};
use mcle_cloud_azure::shaper::GENERIC_RESOURCE;
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;

fn items<'a>(body: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    body["properties"][key].as_array().into_iter().flatten()
}

fn name(v: &Value) -> &str {
    v["name"].as_str().unwrap_or_default()
}

fn invalid(code: &str, msg: String) -> CloudError {
    CloudError::invalid(msg).with_code(code)
}

fn missing(target: &str, referrer: &str) -> CloudError {
    invalid(
        "InvalidResourceReference",
        format!(
            "Resource {target} referenced by resource {referrer} was not found. Please make sure \
             that the referenced resource exists, and that both resources are in the same region."
        ),
    )
}

/// `(collection, reference field, collection it must name)`; a field ending in `[]` is a list.
const REFERENCES: [(&str, &str, &str); 10] = [
    (
        "loadBalancingRules",
        "frontendIPConfiguration",
        "frontendIPConfigurations",
    ),
    (
        "loadBalancingRules",
        "backendAddressPool",
        "backendAddressPools",
    ),
    (
        "loadBalancingRules",
        "backendAddressPools[]",
        "backendAddressPools",
    ),
    ("loadBalancingRules", "probe", "probes"),
    (
        "inboundNatRules",
        "frontendIPConfiguration",
        "frontendIPConfigurations",
    ),
    (
        "inboundNatRules",
        "backendAddressPool",
        "backendAddressPools",
    ),
    (
        "inboundNatPools",
        "frontendIPConfiguration",
        "frontendIPConfigurations",
    ),
    (
        "outboundRules",
        "frontendIPConfigurations[]",
        "frontendIPConfigurations",
    ),
    ("outboundRules", "backendAddressPool", "backendAddressPools"),
    ("loadBalancingRules", "outboundRule", "outboundRules"),
];

/// The ids an item names through `field`.
pub fn referred<'a>(item: &'a Value, field: &str) -> Vec<&'a str> {
    match field.strip_suffix("[]") {
        Some(f) => item["properties"][f]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["id"].as_str())
            .collect(),
        None => item["properties"][field]["id"]
            .as_str()
            .into_iter()
            .collect(),
    }
}

pub fn references() -> &'static [(&'static str, &'static str, &'static str)] {
    &REFERENCES
}

fn one_of(item: &Value, field: &str, allowed: &[&str]) -> Result<(), CloudError> {
    match item["properties"][field].as_str() {
        Some(v) if !allowed.iter().any(|a| a.eq_ignore_ascii_case(v)) => Err(invalid(
            "InvalidParameter",
            format!(
                "The value '{v}' of '{field}' in '{}' is not one of {}.",
                name(item),
                allowed.join(", ")
            ),
        )),
        _ => Ok(()),
    }
}

fn within(item: &Value, field: &str, min: u64, max: u64) -> Result<(), CloudError> {
    let v = &item["properties"][field];
    if v.is_null() || v.as_u64().is_some_and(|v| (min..=max).contains(&v)) {
        return Ok(());
    }
    Err(invalid(
        "InvalidParameter",
        format!(
            "The value {v} of '{field}' in '{}' must be between {min} and {max}.",
            name(item)
        ),
    ))
}

pub fn validate(
    engine: &CrudEngine,
    sb: &SandboxId,
    lb_id: &str,
    body: &Value,
) -> Result<(), CloudError> {
    let sku = body["sku"]["name"].as_str().unwrap_or("Basic");
    if !["Basic", "Standard", "Gateway"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(sku))
    {
        return Err(invalid(
            "InvalidParameter",
            format!("The value '{sku}' of 'sku.name' is not allowed."),
        ));
    }
    for (_, key) in CHILDREN {
        let mut seen: Vec<String> = Vec::new();
        for item in items(body, key) {
            let n = name(item).to_ascii_lowercase();
            if n.is_empty() {
                return Err(invalid(
                    "InvalidRequestFormat",
                    format!("Every item of '{key}' needs a name."),
                ));
            }
            if seen.contains(&n) {
                return Err(invalid(
                    "InvalidRequestFormat",
                    format!("'{key}' has more than one item named '{}'.", name(item)),
                ));
            }
            seen.push(n);
        }
    }
    for (from, field, to) in REFERENCES {
        for item in items(body, from) {
            for target in referred(item, field) {
                let prefix = format!("{lb_id}/{to}/").to_ascii_lowercase();
                let lower = target.to_ascii_lowercase();
                let found = lower
                    .strip_prefix(&prefix)
                    .is_some_and(|n| items(body, to).any(|i| name(i).eq_ignore_ascii_case(n)));
                if !found {
                    return Err(missing(target, &format!("{lb_id}/{from}/{}", name(item))));
                }
            }
        }
    }
    frontends(engine, sb, lb_id, sku, body)?;
    probes(body)?;
    rules(body)
}

fn frontends(
    engine: &CrudEngine,
    sb: &SandboxId,
    lb_id: &str,
    sku: &str,
    body: &Value,
) -> Result<(), CloudError> {
    let mut addresses: Vec<String> = Vec::new();
    for fe in items(body, "frontendIPConfigurations") {
        let own = format!("{lb_id}/frontendIPConfigurations/{}", name(fe));
        let p = &fe["properties"];
        let ip = p["publicIPAddress"]["id"].as_str();
        let subnet = p["subnet"]["id"].as_str();
        if ip.is_some() && subnet.is_some() {
            return Err(invalid(
                "InvalidRequestFormat",
                format!(
                    "Frontend '{}' cannot have both a subnet and a public IP.",
                    name(fe)
                ),
            ));
        }
        if let Some(subnet) = subnet {
            if subnet_prefix(engine, sb, subnet).is_none() {
                return Err(missing(subnet, &own));
            }
        }
        let Some(ip) = ip else { continue };
        let key = ip.to_ascii_lowercase();
        if addresses.contains(&key) {
            return Err(invalid(
                "PublicIPAddressInUse",
                format!("Public IP address {ip} is referenced by multiple IP configurations."),
            ));
        }
        addresses.push(key.clone());
        let rec = engine
            .get(sb, GENERIC_RESOURCE, &key)
            .filter(|r| {
                r.body["type"]
                    .as_str()
                    .is_some_and(|t| t.eq_ignore_ascii_case("Microsoft.Network/publicIPAddresses"))
            })
            .ok_or_else(|| missing(ip, &own))?;
        if let Some(by) = rec.body["properties"]["ipConfiguration"]["id"].as_str() {
            if !by
                .to_ascii_lowercase()
                .starts_with(&format!("{lb_id}/").to_ascii_lowercase())
            {
                return Err(invalid(
                    "PublicIPAddressInUse",
                    format!("Resource {ip} is already in use by {by}."),
                ));
            }
        }
        if let Some(have) = rec.body["sku"]["name"].as_str() {
            if !have.eq_ignore_ascii_case(sku) && !sku.eq_ignore_ascii_case("Gateway") {
                return Err(invalid(
                    "PublicIPAndLBSkuDontMatch",
                    format!("{sku} load balancers cannot use a {have} SKU public IP address."),
                ));
            }
        }
    }
    Ok(())
}

fn probes(body: &Value) -> Result<(), CloudError> {
    for probe in items(body, "probes") {
        one_of(probe, "protocol", &["Http", "Https", "Tcp"])?;
        within(probe, "port", 1, 65535)?;
        within(probe, "intervalInSeconds", 5, 2_147_483_646)?;
        within(probe, "numberOfProbes", 1, 2_147_483_647)?;
        let p = &probe["properties"];
        let web = p["protocol"]
            .as_str()
            .is_some_and(|v| v.to_ascii_lowercase().starts_with("http"));
        if web && p["requestPath"].as_str().unwrap_or_default().is_empty() {
            return Err(invalid(
                "InvalidParameter",
                format!("Probe '{}' needs a requestPath.", name(probe)),
            ));
        }
    }
    Ok(())
}

fn first<'a>(item: &'a Value, field: &str) -> Option<&'a str> {
    referred(item, field).first().copied()
}

fn rules(body: &Value) -> Result<(), CloudError> {
    let mut fronts: Vec<(String, String, u64, &str)> = Vec::new();
    let mut backs: Vec<(String, String, u64, &str)> = Vec::new();
    for (key, kind) in [("loadBalancingRules", "rule"), ("inboundNatRules", "nat")] {
        for rule in items(body, key) {
            one_of(rule, "protocol", &["Tcp", "Udp", "All"])?;
            one_of(
                rule,
                "loadDistribution",
                &["Default", "SourceIP", "SourceIPProtocol"],
            )?;
            within(rule, "frontendPort", 0, 65534)?;
            within(rule, "backendPort", 0, 65535)?;
            within(rule, "idleTimeoutInMinutes", 4, 100)?;
            let p = &rule["properties"];
            let protocol = p["protocol"].as_str().unwrap_or("Tcp").to_ascii_lowercase();
            let (front, back) = (p["frontendPort"].as_u64(), p["backendPort"].as_u64());
            if protocol == "all" && (front.is_some_and(|v| v != 0) || back.is_some_and(|v| v != 0))
            {
                return Err(invalid(
                    "InvalidParameter",
                    format!(
                        "Rule '{}' with protocol All needs both ports to be 0.",
                        name(rule)
                    ),
                ));
            }
            if let (Some(fe), Some(port)) = (first(rule, "frontendIPConfiguration"), front) {
                let fe = fe.to_ascii_lowercase();
                let clash = fronts
                    .iter()
                    .find(|(f, pr, po, _)| *f == fe && *pr == protocol && *po == port);
                if let Some((.., other)) = clash {
                    return Err(invalid(
                        "RulesUseSameFrontendPortAndProtocol",
                        format!(
                            "'{}' and '{}' use the same frontend, protocol and port {port}.",
                            name(rule),
                            other
                        ),
                    ));
                }
                fronts.push((fe, protocol.clone(), port, name(rule)));
            }
            if kind == "rule" && p["enableFloatingIP"] != serde_json::json!(true) {
                let pool = first(rule, "backendAddressPool")
                    .or_else(|| first(rule, "backendAddressPools[]"));
                if let (Some(pool), Some(port)) = (pool, back) {
                    let pool = pool.to_ascii_lowercase();
                    if backs
                        .iter()
                        .any(|(f, pr, po, _)| *f == pool && *pr == protocol && *po == port)
                    {
                        return Err(invalid(
                            "RulesUseSameBackendPortProtocolAndPool",
                            format!(
                                "Rule '{}' uses the same backend port, protocol and pool as \
                                 another rule without floating IP.",
                                name(rule)
                            ),
                        ));
                    }
                    backs.push((pool, protocol, port, name(rule)));
                }
            }
        }
    }
    Ok(())
}
