//! A task definition, with a request's overrides, as a compute workload.
//!
//! What would reach past the container (privileged mode, the host's paths, networks or devices,
//! added capabilities) is refused, as is anything MCLE would otherwise have to ignore.

use crate::client_error;
use mcle_engine_compute::{image, ContainerDef};
use mcle_sdk::traits::{ContainerSpec, Limits};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;

/// A definition's container, and what still needs a call to another service.
pub struct Container {
    pub def: ContainerDef,
    /// `(variable, ARN or parameter name)` from `secrets`.
    pub secrets: Vec<(String, String)>,
    pub logs: Option<LogConfig>,
}

#[derive(Clone, Debug)]
pub struct LogConfig {
    pub group: String,
    pub region: Option<String>,
    pub prefix: Option<String>,
    pub create_group: bool,
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

/// Whether a field asks for something: not absent, null, false, or empty.
fn set(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_u64() != Some(0),
        Value::Bool(true) => true,
    }
}

/// A number that AWS sends as a number or a string.
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn refuse(what: &str) -> CloudError {
    client_error(format!("MCLE does not run a task with {what}"))
}

fn check_definition(def: &Value) -> Result<(), CloudError> {
    if def["networkMode"] == "host" {
        return Err(refuse("host networking (networkMode host)"));
    }
    for (field, what) in [
        ("volumes", "volumes"),
        ("pidMode", "pidMode"),
        ("ipcMode", "ipcMode"),
        ("proxyConfiguration", "a proxy configuration"),
        ("inferenceAccelerators", "inference accelerators"),
    ] {
        if set(&def[field]) {
            return Err(refuse(what));
        }
    }
    Ok(())
}

fn check_container(c: &Value) -> Result<(), CloudError> {
    for (field, what) in [
        ("privileged", "a privileged container"),
        ("mountPoints", "mount points"),
        ("volumesFrom", "volumesFrom"),
        ("links", "container links"),
        ("dockerSecurityOptions", "docker security options"),
        ("systemControls", "system controls"),
        ("ulimits", "ulimits"),
        ("resourceRequirements", "GPU or accelerator requirements"),
        ("repositoryCredentials", "private repository credentials"),
        ("firelensConfiguration", "FireLens"),
        ("dependsOn", "container dependencies (dependsOn)"),
        ("extraHosts", "extra hosts"),
        ("dnsServers", "DNS servers"),
        ("dnsSearchDomains", "DNS search domains"),
        ("environmentFiles", "environment files"),
        ("interactive", "an interactive container"),
        ("pseudoTerminal", "a pseudo terminal"),
    ] {
        if set(&c[field]) {
            return Err(refuse(what));
        }
    }
    let linux = &c["linuxParameters"];
    for (value, what) in [
        (&linux["capabilities"]["add"], "added Linux capabilities"),
        (&linux["devices"], "host devices"),
        (&linux["sharedMemorySize"], "a shared memory size"),
        (&linux["tmpfs"], "tmpfs mounts"),
    ] {
        if set(value) {
            return Err(refuse(what));
        }
    }
    Ok(())
}

fn log_config(c: &Value) -> Result<Option<LogConfig>, CloudError> {
    let config = &c["logConfiguration"];
    match config["logDriver"].as_str() {
        None => Ok(None),
        Some("awslogs") => {
            let options = &config["options"];
            let text = |k: &str| options[k].as_str().map(str::to_string);
            let group = text("awslogs-group")
                .filter(|g| !g.is_empty())
                .ok_or_else(|| client_error("The log driver awslogs needs awslogs-group"))?;
            Ok(Some(LogConfig {
                group,
                region: text("awslogs-region"),
                prefix: text("awslogs-stream-prefix"),
                create_group: options["awslogs-create-group"] == "true",
            }))
        }
        Some(other) => Err(refuse(&format!(
            "the log driver {other} (only awslogs is delivered)"
        ))),
    }
}

/// A repository of this account in MCLE's own registry.
fn ecr(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    matches!(labels[..], [_, "dkr", "ecr", _, "amazonaws", "com", ..])
}

/// The containers of `def` as `overrides` change them.
pub fn containers(
    sb: &SandboxId,
    def: &Value,
    overrides: &Value,
) -> Result<Vec<Container>, CloudError> {
    check_definition(def)?;
    let all = def["containerDefinitions"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| client_error("The task definition has no containers"))?;
    let changes: Vec<&Value> = overrides["containerOverrides"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    if let Some(unknown) = changes
        .iter()
        .find(|o| !all.iter().any(|c| c["name"] == o["name"]))
    {
        return Err(client_error(format!(
            "Override for container named {} is not a container in the TaskDefinition",
            unknown["name"].as_str().unwrap_or_default()
        )));
    }
    let task_memory = number(&overrides["memory"]).or_else(|| number(&def["memory"]));
    let task_cpu = number(&overrides["cpu"]).or_else(|| number(&def["cpu"]));
    let mut out = Vec::new();
    for c in all {
        check_container(c)?;
        let name = c["name"].as_str().unwrap_or_default().to_string();
        let change = changes.iter().find(|o| o["name"] == c["name"]);
        let changed = |k: &str| change.map(|o| &o[k]).filter(|v| !v.is_null());
        for k in ["environmentFiles", "resourceRequirements"] {
            if changed(k).is_some_and(set) {
                return Err(refuse(k));
            }
        }
        let mut env: std::collections::BTreeMap<String, String> = Default::default();
        for list in [Some(&c["environment"]), changed("environment")]
            .into_iter()
            .flatten()
        {
            for kv in list.as_array().into_iter().flatten() {
                if let Some(k) = kv["name"].as_str() {
                    env.insert(k.into(), kv["value"].as_str().unwrap_or_default().into());
                }
            }
        }
        let memory = changed("memory")
            .and_then(number)
            .or_else(|| number(&c["memory"]))
            .or_else(|| changed("memoryReservation").and_then(number))
            .or(task_memory)
            .unwrap_or(0);
        let cpu = changed("cpu")
            .and_then(number)
            .or_else(|| number(&c["cpu"]))
            .filter(|c| *c > 0)
            .or(task_cpu)
            .unwrap_or(0);
        let reference = c["image"]
            .as_str()
            .filter(|i| !i.is_empty())
            .ok_or_else(|| client_error("Container.image should not be null or empty."))?;
        let secrets = c["secrets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some((
                    s["name"].as_str()?.to_string(),
                    s["valueFrom"].as_str()?.to_string(),
                ))
            })
            .collect();
        out.push(Container {
            def: ContainerDef {
                name,
                spec: ContainerSpec {
                    image: image(sb, reference, ecr),
                    entrypoint: strings(&c["entryPoint"]),
                    command: strings(changed("command").unwrap_or(&c["command"])),
                    env,
                    working_dir: c["workingDirectory"].as_str().map(str::to_string),
                    limits: limits(memory, cpu),
                    ..Default::default()
                },
                essential: c["essential"] != false,
                user: c["user"].as_str().map(str::to_string),
                mounts: Vec::new(),
            },
            secrets,
            logs: log_config(c)?,
        });
    }
    Ok(out)
}

/// Memory in MiB and CPU units (1024 to a CPU) as what one container may use.
fn limits(memory: u64, cpu: u64) -> Limits {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
    Limits {
        memory_mb: match memory {
            0 => 0,
            m => u32::try_from(m.clamp(6, 1024 * 1024)).unwrap_or(u32::MAX),
        },
        cpus: match cpu {
            0 => 0,
            c => u32::try_from(c.div_ceil(1024).min(cores)).unwrap_or(1),
        },
        pids: 4096,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn of(def: Value) -> Result<Vec<Container>, CloudError> {
        containers(&SandboxId::default(), &def, &Value::Null)
    }

    #[test]
    fn what_reaches_past_the_container_is_refused() {
        let base = json!({"containerDefinitions": [{"name": "a", "image": "x:1"}]});
        assert_eq!(of(base.clone()).unwrap().len(), 1);
        for (field, value) in [
            ("privileged", json!(true)),
            (
                "mountPoints",
                json!([{"sourceVolume": "v", "containerPath": "/x"}]),
            ),
            (
                "linuxParameters",
                json!({"capabilities": {"add": ["SYS_ADMIN"]}}),
            ),
            (
                "linuxParameters",
                json!({"devices": [{"hostPath": "/dev/mem"}]}),
            ),
            ("dockerSecurityOptions", json!(["seccomp:unconfined"])),
            ("logConfiguration", json!({"logDriver": "syslog"})),
        ] {
            let mut def = base.clone();
            def["containerDefinitions"][0][field] = value;
            assert_eq!(
                of(def).err().map(|e| e.code),
                Some("ClientException".into()),
                "{field}"
            );
        }
        for (field, value) in [
            ("networkMode", json!("host")),
            ("pidMode", json!("host")),
            (
                "volumes",
                json!([{"name": "v", "host": {"sourcePath": "/etc"}}]),
            ),
        ] {
            let mut def = base.clone();
            def[field] = value;
            assert!(of(def).is_err(), "{field}");
        }
    }
}
