//! What a container app becomes in the compute engine, and the requests to its hostname.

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
pub fn acr(host: &str) -> bool {
    host.ends_with(".azurecr.io")
}

/// The workload of an app's `properties`. Scaling to zero is not modelled.
pub fn spec(sb: &SandboxId, name: &str, properties: &Value) -> Result<WorkloadSpec, CloudError> {
    let template = &properties["template"];
    let configuration = &properties["configuration"];
    for (value, what) in [
        (&template["volumes"], "volumes"),
        (&template["initContainers"], "init containers"),
        (&template["serviceBinds"], "service bindings"),
    ] {
        if set(value) {
            return Err(refuse(what));
        }
    }
    if configuration["dapr"]["enabled"] == true {
        return Err(refuse("Dapr"));
    }
    let secrets: BTreeMap<&str, &str> = configuration["secrets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| Some((s["name"].as_str()?, s["value"].as_str()?)))
        .collect();
    let ingress = &configuration["ingress"];
    let mut out = WorkloadSpec {
        ingress_port: ingress["targetPort"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0),
        restart: Restart::Always,
        ..Default::default()
    };
    for c in template["containers"].as_array().into_iter().flatten() {
        if set(&c["volumeMounts"]) {
            return Err(refuse("volume mounts"));
        }
        let image = c["image"]
            .as_str()
            .filter(|i| !i.is_empty())
            .ok_or_else(|| invalid("A container needs an image."))?;
        let mut env = BTreeMap::from([("CONTAINER_APP_NAME".to_string(), name.to_string())]);
        for kv in c["env"].as_array().into_iter().flatten() {
            let Some(k) = kv["name"].as_str() else {
                continue;
            };
            let value = match kv["secretRef"].as_str() {
                Some(secret) => *secrets.get(secret).ok_or_else(|| {
                    invalid(format!(
                        "The secret '{secret}' has no value MCLE holds (Key Vault references \
                         are not resolved)."
                    ))
                })?,
                None => kv["value"].as_str().unwrap_or_default(),
            };
            env.insert(k.to_string(), value.to_string());
        }
        let limits = app::limits(
            c["resources"]["memory"]
                .as_str()
                .and_then(app::bytes)
                .unwrap_or(1 << 30),
            c["resources"]["cpu"].as_f64().unwrap_or(0.5),
        );
        out.containers.push(app::container(
            c["name"].as_str().unwrap_or(name),
            mcle_engine_compute::image(sb, image, acr),
            strings(&c["command"]),
            strings(&c["args"]),
            env,
            limits,
        ));
    }
    let min = template["scale"]["minReplicas"]
        .as_u64()
        .unwrap_or(0)
        .max(1);
    out.replicas = u32::try_from(min).unwrap_or(u32::MAX);
    out.revision = app::label(&format!("{template}{secrets:?}{ingress}"));
    mcle_engine_compute::check(&out)?;
    Ok(out)
}
