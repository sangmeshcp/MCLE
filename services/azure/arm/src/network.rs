//! The references of network interfaces and public IP addresses, which are generic resources
//! other services link to.

use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};

const NIC: &str = "Microsoft.Network/networkInterfaces";
const PUBLIC_IP: &str = "Microsoft.Network/publicIPAddresses";
const RES: &str = mcle_cloud_azure::shaper::GENERIC_RESOURCE;
const LB: &str = "load_balancer";

fn is(body: &Value, ty: &str) -> bool {
    body["type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case(ty))
}

fn ip_configurations(nic: &Value) -> impl Iterator<Item = &Value> {
    nic["properties"]["ipConfigurations"]
        .as_array()
        .into_iter()
        .flatten()
}

fn missing(target: &str, referrer: &str) -> CloudError {
    CloudError::invalid(format!(
        "Resource {target} referenced by resource {referrer} was not found. Please make sure that \
         the referenced resource exists, and that both resources are in the same region."
    ))
    .with_code("InvalidResourceReference")
}

/// Whether `id` names a child of a stored load balancer in `collection`.
fn load_balancer_child(engine: &CrudEngine, sb: &SandboxId, id: &str, collection: &str) -> bool {
    let key = id.to_ascii_lowercase();
    let Some((lb, rest)) = key.split_once(&format!("/{}/", collection.to_ascii_lowercase())) else {
        return false;
    };
    engine.get(sb, LB, lb).is_some_and(|r| {
        r.body["properties"][collection]
            .as_array()
            .into_iter()
            .flatten()
            .any(|i| {
                i["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(rest))
            })
    })
}

/// Refuse a network interface that points at a public IP or load balancer child that does not
/// exist, and drop the read-only link to its virtual machine from the request.
pub fn check_write(
    engine: &CrudEngine,
    sb: &SandboxId,
    body: &mut Value,
) -> Result<(), CloudError> {
    if !is(body, NIC) {
        return Ok(());
    }
    if let Some(p) = body["properties"].as_object_mut() {
        p.remove("virtualMachine");
    }
    let id = body["id"].as_str().unwrap_or_default().to_string();
    for c in ip_configurations(body) {
        let p = &c["properties"];
        if let Some(ip) = p["publicIPAddress"]["id"].as_str() {
            let key = ip.to_ascii_lowercase();
            let held = engine
                .get(sb, RES, &key)
                .filter(|r| is(&r.body, PUBLIC_IP))
                .ok_or_else(|| missing(ip, &id))?;
            if let Some(by) = held.body["properties"]["ipConfiguration"]["id"].as_str() {
                if !by
                    .to_ascii_lowercase()
                    .starts_with(&format!("{}/", id.to_ascii_lowercase()))
                {
                    return Err(CloudError::invalid(format!(
                        "Resource {ip} is already in use by {by}."
                    ))
                    .with_code("PublicIPAddressInUse"));
                }
            }
        }
        for (field, collection) in [
            ("loadBalancerBackendAddressPools", "backendAddressPools"),
            ("loadBalancerInboundNatRules", "inboundNatRules"),
        ] {
            for r in p[field].as_array().into_iter().flatten() {
                let target = r["id"].as_str().unwrap_or_default();
                if !load_balancer_child(engine, sb, target, collection) {
                    return Err(missing(target, &id));
                }
            }
        }
    }
    Ok(())
}

/// Point each public IP address at the IP configuration that uses it, and free those `nic`
/// no longer uses. `now` is `None` once the interface is gone.
pub fn link_public_ips(
    engine: &CrudEngine,
    sb: &SandboxId,
    previous: Option<&Value>,
    now: Option<&Value>,
) -> Result<(), CloudError> {
    let used = |nic: Option<&Value>| -> Vec<(String, String)> {
        let Some(nic) = nic.filter(|n| is(n, NIC)) else {
            return Vec::new();
        };
        let id = nic["id"].as_str().unwrap_or_default();
        ip_configurations(nic)
            .filter_map(|c| {
                let ip = c["properties"]["publicIPAddress"]["id"].as_str()?;
                let name = c["name"].as_str().unwrap_or_default();
                Some((
                    ip.to_ascii_lowercase(),
                    format!("{id}/ipConfigurations/{name}"),
                ))
            })
            .collect()
    };
    let new = used(now);
    for (ip, _) in used(previous) {
        if !new.iter().any(|(i, _)| *i == ip) {
            set_ip_configuration(engine, sb, &ip, None)?;
        }
    }
    for (ip, by) in new {
        set_ip_configuration(engine, sb, &ip, Some(&by))?;
    }
    Ok(())
}

fn set_ip_configuration(
    engine: &CrudEngine,
    sb: &SandboxId,
    ip: &str,
    by: Option<&str>,
) -> Result<(), CloudError> {
    if let Some(rec) = engine.get(sb, RES, ip) {
        let mut body = rec.body.clone();
        if let Some(p) = body["properties"].as_object_mut() {
            match by {
                Some(by) => p.insert("ipConfiguration".into(), json!({"id": by})),
                None => p.remove("ipConfiguration"),
            };
        }
        engine.replace(sb, rec, body)?;
    }
    Ok(())
}

/// A network interface or public IP address in use cannot be deleted.
pub fn check_delete(body: &Value) -> Result<(), CloudError> {
    let id = body["id"].as_str().unwrap_or_default();
    let p = &body["properties"];
    if is(body, NIC) {
        if let Some(vm) = p["virtualMachine"]["id"].as_str() {
            return Err(CloudError::invalid(format!(
                "Network Interface {id} is used by existing resource {vm}. In order to delete the \
                 network interface, it must be dissociated from the resource."
            ))
            .with_code("NicInUse"));
        }
    }
    if is(body, PUBLIC_IP) {
        if let Some(by) = p["ipConfiguration"]["id"].as_str() {
            return Err(CloudError::invalid(format!(
                "Public IP address {id} can not be deleted since it is still allocated to resource \
                 {by}."
            ))
            .with_code("PublicIPAddressCannotBeDeleted"));
        }
    }
    Ok(())
}
