//! A job definition's container, with a job's overrides, as a container of the compute engine.
//! What would reach past the container, or that MCLE would have to ignore, is refused.

use crate::{refused, text};
use mcle_engine_compute::{image, ContainerDef};
use mcle_sdk::traits::{ContainerSpec, Limits};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn set(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// The `VCPU` or `MEMORY` of `resourceRequirements`.
fn requirement<'a>(properties: &'a Value, kind: &str) -> Option<&'a str> {
    properties["resourceRequirements"]
        .as_array()?
        .iter()
        .find(|r| r["type"] == kind)
        .and_then(|r| r["value"].as_str())
}

/// `(vCPUs, MiB)` a container asks for.
pub(crate) fn size(properties: &Value, overrides: &Value) -> (f64, u64) {
    let vcpus = requirement(overrides, "VCPU")
        .and_then(|v| v.parse().ok())
        .or_else(|| overrides["vcpus"].as_f64())
        .or_else(|| requirement(properties, "VCPU").and_then(|v| v.parse().ok()))
        .or_else(|| properties["vcpus"].as_f64())
        .unwrap_or(1.0);
    let memory = requirement(overrides, "MEMORY")
        .and_then(|v| v.parse().ok())
        .or_else(|| overrides["memory"].as_u64())
        .or_else(|| requirement(properties, "MEMORY").and_then(|v| v.parse().ok()))
        .or_else(|| properties["memory"].as_u64())
        .unwrap_or(0);
    (vcpus, memory)
}

fn check_requirements(properties: &Value) -> Result<(), CloudError> {
    for r in properties["resourceRequirements"]
        .as_array()
        .into_iter()
        .flatten()
    {
        match text(&r["type"]) {
            "VCPU" if text(&r["value"]).parse::<f64>().is_ok_and(|v| v > 0.0) => {}
            "MEMORY" if text(&r["value"]).parse::<u64>().is_ok_and(|v| v >= 4) => {}
            "GPU" => return Err(refused("MCLE does not give containers a GPU")),
            _ => return Err(refused("invalid resourceRequirements")),
        }
    }
    Ok(())
}

/// The checks `RegisterJobDefinition` makes on `containerProperties`.
pub(crate) fn check_properties(p: &Value, fargate: bool) -> Result<(), CloudError> {
    if text(&p["image"]).is_empty() {
        return Err(refused("containerProperties.image is required"));
    }
    for (member, what) in [
        ("volumes", "volumes"),
        ("mountPoints", "mount points"),
        ("privileged", "a privileged container"),
        ("readonlyRootFilesystem", "a read-only root file system"),
        ("ulimits", "ulimits"),
        ("instanceType", "instanceType"),
        ("repositoryCredentials", "private repository credentials"),
        ("secrets", "secrets"),
        ("enableExecuteCommand", "execute command"),
        ("ephemeralStorage", "ephemeral storage sizes"),
    ] {
        if set(&p[member]) {
            return Err(refused(format!("MCLE does not run a job with {what}")));
        }
    }
    if p["linuxParameters"]
        .as_object()
        .is_some_and(|o| o.values().any(set))
    {
        return Err(refused("MCLE does not run a job with linuxParameters"));
    }
    if p["runtimePlatform"]["cpuArchitecture"] == "ARM64"
        || p["runtimePlatform"]["operatingSystemFamily"]
            .as_str()
            .is_some_and(|o| o != "LINUX")
    {
        return Err(refused("MCLE runs jobs only on LINUX/X86_64"));
    }
    let log = &p["logConfiguration"];
    if !log.is_null() && log["logDriver"] != "awslogs" {
        return Err(refused("MCLE delivers only the awslogs log driver"));
    }
    check_requirements(p)?;
    let (vcpus, memory) = size(p, &Value::Null);
    let has_vcpus = requirement(p, "VCPU").is_some() || p["vcpus"].as_u64().is_some();
    if !has_vcpus || memory < 4 || vcpus <= 0.0 {
        return Err(refused(
            "a container job needs vCPUs and at least 4 MiB of memory",
        ));
    }
    if fargate && text(&p["executionRoleArn"]).is_empty() {
        return Err(refused("Fargate jobs need an executionRoleArn"));
    }
    Ok(())
}

/// `Ref::name` words of a command, replaced by the job's parameters.
fn substitute(command: &Value, parameters: &Value) -> Vec<String> {
    command
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|word| match word.strip_prefix("Ref::") {
            Some(name) => parameters[name].as_str().unwrap_or(word).to_string(),
            None => word.to_string(),
        })
        .collect()
}

/// The `environment` a job runs with: the definition's, then the overrides'.
pub(crate) fn environment(p: &Value, overrides: &Value) -> Result<Value, CloudError> {
    let mut all: BTreeMap<&str, &str> = BTreeMap::new();
    for list in [&p["environment"], &overrides["environment"]] {
        for pair in list.as_array().into_iter().flatten() {
            let name = text(&pair["name"]);
            if name.starts_with("AWS_BATCH") {
                return Err(refused(
                    "environment variable names must not start with AWS_BATCH",
                ));
            }
            all.insert(name, text(&pair["value"]));
        }
    }
    Ok(all
        .into_iter()
        .map(|(name, value)| json!({"name": name, "value": value}))
        .collect())
}

/// The `container` member of a job: what it was submitted to run.
pub(crate) fn detail(
    p: &Value,
    overrides: &Value,
    parameters: &Value,
) -> Result<Value, CloudError> {
    if set(&overrides["instanceType"]) {
        return Err(refused("MCLE does not support instanceType"));
    }
    check_requirements(overrides)?;
    let (vcpus, memory) = size(p, overrides);
    let command = overrides
        .get("command")
        .filter(|c| set(c))
        .unwrap_or(&p["command"]);
    let mut out = json!({
        "image": p["image"],
        "command": substitute(command, parameters),
        "vcpus": vcpus.ceil() as u64,
        "memory": memory,
        "environment": environment(p, overrides)?,
        "resourceRequirements": [
            {"type": "VCPU", "value": format!("{vcpus}")},
            {"type": "MEMORY", "value": format!("{memory}")},
        ],
        "volumes": [], "mountPoints": [], "ulimits": [], "networkInterfaces": [],
    });
    for member in [
        "jobRoleArn",
        "executionRoleArn",
        "user",
        "logConfiguration",
        "networkConfiguration",
        "fargatePlatformConfiguration",
        "runtimePlatform",
    ] {
        if !p[member].is_null() {
            out[member] = p[member].clone();
        }
    }
    Ok(out)
}

/// A repository of this account in MCLE's own registry.
fn ecr(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    matches!(labels[..], [_, "dkr", "ecr", _, "amazonaws", "com", ..])
}

/// The container of a job whose `container` member is `detail`, with `env` added.
pub(crate) fn container(
    sb: &SandboxId,
    detail: &Value,
    env: BTreeMap<String, String>,
) -> ContainerDef {
    let mut all = env;
    for pair in detail["environment"].as_array().into_iter().flatten() {
        all.insert(text(&pair["name"]).into(), text(&pair["value"]).into());
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    let memory = detail["memory"].as_u64().unwrap_or(0);
    ContainerDef {
        name: "default".into(),
        spec: ContainerSpec {
            image: image(sb, text(&detail["image"]), ecr),
            command: detail["command"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| c.as_str().map(String::from))
                .collect(),
            env: all,
            limits: Limits {
                memory_mb: u32::try_from(memory.clamp(6, 1024 * 1024)).unwrap_or(u32::MAX),
                cpus: u32::try_from(detail["vcpus"].as_u64().unwrap_or(1).clamp(1, cores))
                    .unwrap_or(1),
                pids: 4096,
            },
            ..Default::default()
        },
        essential: true,
        user: detail["user"].as_str().map(str::to_string),
        mounts: Vec::new(),
    }
}
