//! What a `CreateContainerInstance` request becomes in the compute engine.

use mcle_cloud_oci::ocid;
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

fn refuse(what: &str) -> CloudError {
    ocid::invalid(format!("MCLE does not run containers with {what}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// An OCI Registry host, whose repositories MCLE's registry holds.
fn ocir(host: &str) -> bool {
    host == "ocir.io" || host.ends_with(".ocir.io")
}

pub fn spec(sb: &SandboxId, request: &Value) -> Result<WorkloadSpec, CloudError> {
    for (field, what) in [
        ("volumes", "volumes"),
        ("imagePullSecrets", "image pull secrets"),
        ("dnsConfig", "a DNS configuration"),
    ] {
        if set(&request[field]) {
            return Err(refuse(what));
        }
    }
    let containers = request["containers"]
        .as_array()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| ocid::invalid("containers is required"))?;
    let shape = &request["shapeConfig"];
    let mut out = WorkloadSpec {
        replicas: 1,
        restart: match request["containerRestartPolicy"].as_str() {
            None | Some("ALWAYS") => Restart::Always,
            Some("NEVER") => Restart::Never,
            Some("ON_FAILURE") => Restart::OnFailure(10),
            Some(_) => return Err(ocid::invalid("containerRestartPolicy is not a policy")),
        },
        ..Default::default()
    };
    for (n, c) in containers.iter().enumerate() {
        for (field, what) in [
            ("volumeMounts", "volume mounts"),
            ("securityContext", "a security context"),
            ("healthChecks", "health checks"),
        ] {
            if set(&c[field]) {
                return Err(refuse(what));
            }
        }
        let image = c["imageUrl"]
            .as_str()
            .filter(|i| !i.is_empty())
            .ok_or_else(|| ocid::invalid("containers.imageUrl is required"))?;
        let env: BTreeMap<String, String> = c["environmentVariables"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect();
        let gigabytes = c["resourceConfig"]["memoryLimitInGBs"]
            .as_f64()
            .or(shape["memoryInGBs"].as_f64())
            .unwrap_or(0.0);
        let cpus = c["resourceConfig"]["vcpusLimit"]
            .as_f64()
            .or(shape["ocpus"].as_f64())
            .unwrap_or(0.0);
        let name = c["displayName"]
            .as_str()
            .map_or_else(|| format!("container-{n}"), str::to_string);
        let mut def = app::container(
            &name,
            mcle_engine_compute::image(sb, image, ocir),
            strings(&c["command"]),
            strings(&c["arguments"]),
            env,
            app::limits((gigabytes * f64::from(1u32 << 30)) as u64, cpus),
        );
        def.spec.working_dir = c["workingDirectory"].as_str().map(str::to_string);
        out.containers.push(def);
    }
    mcle_engine_compute::check(&out)?;
    Ok(out)
}
