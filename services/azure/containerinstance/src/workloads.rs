//! What a container group becomes in the compute engine.

use mcle_engine_compute::{app, Restart, WorkloadSpec};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;
use std::collections::BTreeMap;

fn set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into()).with_code("InvalidRequestContent")
}

fn refuse(what: &str) -> CloudError {
    invalid(format!("MCLE does not run containers with {what}."))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// An Azure Container Registry whose repositories MCLE's registry holds.
fn acr(host: &str) -> bool {
    host.ends_with(".azurecr.io")
}

/// The port a public group is reached on.
pub fn public_port(properties: &Value) -> Option<u16> {
    let address = &properties["ipAddress"];
    if address["type"] != "Public" {
        return None;
    }
    address["ports"][0]["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
}

pub fn spec(sb: &SandboxId, properties: &Value) -> Result<WorkloadSpec, CloudError> {
    for (field, what) in [
        ("volumes", "volumes"),
        ("initContainers", "init containers"),
        ("imageRegistryCredentials", "private registry credentials"),
        ("dnsConfig", "a DNS configuration"),
        ("subnetIds", "a virtual network"),
        ("extensions", "extensions"),
    ] {
        if set(&properties[field]) {
            return Err(refuse(what));
        }
    }
    let mut out = WorkloadSpec {
        replicas: 1,
        ingress_port: public_port(properties),
        restart: match properties["restartPolicy"].as_str() {
            None | Some("Always") => Restart::Always,
            Some("Never") => Restart::Never,
            Some("OnFailure") => Restart::OnFailure(10),
            Some(_) => return Err(invalid("restartPolicy is not a policy.")),
        },
        ..Default::default()
    };
    let containers = properties["containers"]
        .as_array()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| invalid("A container group needs at least one container."))?;
    for c in containers {
        let p = &c["properties"];
        for (field, what) in [
            ("volumeMounts", "volume mounts"),
            ("securityContext", "a security context"),
            ("livenessProbe", "probes"),
            ("readinessProbe", "probes"),
        ] {
            if set(&p[field]) {
                return Err(refuse(what));
            }
        }
        if set(&p["resources"]["requests"]["gpu"]) {
            return Err(refuse("GPUs"));
        }
        let name = c["name"]
            .as_str()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| invalid("A container needs a name."))?;
        let image = p["image"]
            .as_str()
            .filter(|i| !i.is_empty())
            .ok_or_else(|| invalid("A container needs an image."))?;
        let env: BTreeMap<String, String> = p["environmentVariables"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|kv| {
                let value = kv["secureValue"].as_str().or(kv["value"].as_str());
                Some((
                    kv["name"].as_str()?.to_string(),
                    value.unwrap_or_default().to_string(),
                ))
            })
            .collect();
        let wanted = &p["resources"]["requests"];
        let memory = wanted["memoryInGB"].as_f64().unwrap_or(1.5);
        out.containers.push(app::container(
            name,
            mcle_engine_compute::image(sb, image, acr),
            strings(&p["command"]),
            Vec::new(),
            env,
            app::limits(
                (memory * f64::from(1u32 << 30)) as u64,
                wanted["cpu"].as_f64().unwrap_or(1.0),
            ),
        ));
    }
    mcle_engine_compute::check(&out)?;
    Ok(out)
}
