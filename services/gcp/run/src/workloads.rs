//! What a Cloud Run service or job template becomes in the compute engine.

use mcle_engine_compute::{app, Restart, WorkloadSpec};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;
use std::collections::BTreeMap;

const DEFAULT_PORT: u16 = 8080;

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
    CloudError::invalid(msg.into()).with_code("INVALID_ARGUMENT")
}

fn refuse(what: &str) -> CloudError {
    invalid(format!("MCLE does not run containers with {what}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// Images of an Artifact Registry or Container Registry that MCLE's registry holds.
fn google_registry(host: &str) -> bool {
    host == "gcr.io" || host.ends_with(".gcr.io") || host.ends_with("-docker.pkg.dev")
}

/// The workload of a `RevisionTemplate` or `TaskTemplate`, with `fixed` set in every container.
pub fn spec(
    sb: &SandboxId,
    template: &Value,
    fixed: &[(&str, String)],
    port: Option<u16>,
) -> Result<WorkloadSpec, CloudError> {
    for (field, what) in [
        ("volumes", "volumes"),
        ("vpcAccess", "VPC access"),
        ("nodeSelector", "GPUs"),
        ("encryptionKey", "a customer-managed encryption key"),
    ] {
        if set(&template[field]) {
            return Err(refuse(what));
        }
    }
    let containers = template["containers"]
        .as_array()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| invalid("template.containers: required"))?;
    let mut out = WorkloadSpec::default();
    for (n, c) in containers.iter().enumerate() {
        for (field, what) in [
            ("volumeMounts", "volume mounts"),
            ("dependsOn", "container dependencies (dependsOn)"),
        ] {
            if set(&c[field]) {
                return Err(refuse(what));
            }
        }
        let image = c["image"]
            .as_str()
            .filter(|i| !i.is_empty())
            .ok_or_else(|| invalid("template.containers.image: required"))?;
        let mut env = BTreeMap::new();
        for kv in c["env"].as_array().into_iter().flatten() {
            if set(&kv["valueSource"]) {
                return Err(refuse("variables from Secret Manager"));
            }
            if let Some(k) = kv["name"].as_str() {
                env.insert(
                    k.to_string(),
                    kv["value"].as_str().unwrap_or_default().to_string(),
                );
            }
        }
        let listen = c["ports"][0]["containerPort"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok());
        if let Some(port) = port {
            // The container that declares a port is the one requests go to.
            if listen.is_some() || (n == 0 && out.ingress_port.is_none()) {
                let port = listen.unwrap_or(port);
                out.ingress_port = Some(port);
                env.insert("PORT".into(), port.to_string());
            }
        }
        for (k, v) in fixed {
            env.entry(k.to_string()).or_insert_with(|| v.clone());
        }
        let limit = &c["resources"]["limits"];
        let limits = app::limits(
            limit["memory"]
                .as_str()
                .and_then(app::bytes)
                .unwrap_or(512 << 20),
            limit["cpu"].as_str().and_then(app::cpus).unwrap_or(1.0),
        );
        let name = c["name"]
            .as_str()
            .map_or_else(|| format!("container-{n}"), str::to_string);
        out.containers.push(app::container(
            &name,
            mcle_engine_compute::image(sb, image, google_registry),
            strings(&c["command"]),
            strings(&c["args"]),
            env,
            limits,
        ));
        out.containers
            .last_mut()
            .into_iter()
            .for_each(|d| d.spec.working_dir = c["workingDir"].as_str().map(str::to_string));
    }
    Ok(out)
}

/// A service: at least one instance, as scaling to zero is not modelled.
pub fn service(
    sb: &SandboxId,
    project: &str,
    name: &str,
    body: &Value,
) -> Result<WorkloadSpec, CloudError> {
    let template = &body["template"];
    let revision = format!("{name}-{}", app::label(&template.to_string()));
    let fixed = [
        ("GOOGLE_CLOUD_PROJECT", project.to_string()),
        ("K_SERVICE", name.to_string()),
        ("K_REVISION", revision.clone()),
    ];
    let mut spec = spec(sb, template, &fixed, Some(DEFAULT_PORT))?;
    let min = [
        &body["scaling"]["minInstanceCount"],
        &template["scaling"]["minInstanceCount"],
    ]
    .into_iter()
    .filter_map(Value::as_u64)
    .max()
    .unwrap_or(0)
    .max(1);
    spec.replicas = u32::try_from(min).unwrap_or(u32::MAX);
    spec.restart = Restart::Always;
    spec.revision = revision;
    mcle_engine_compute::check(&spec)?;
    Ok(spec)
}

/// An execution of a job.
pub fn job(
    sb: &SandboxId,
    project: &str,
    name: &str,
    body: &Value,
) -> Result<WorkloadSpec, CloudError> {
    let execution = &body["template"];
    let task = &execution["template"];
    let count = execution["taskCount"].as_u64().unwrap_or(1).max(1);
    let fixed = [
        ("GOOGLE_CLOUD_PROJECT", project.to_string()),
        ("CLOUD_RUN_JOB", name.to_string()),
        ("CLOUD_RUN_TASK_COUNT", count.to_string()),
    ];
    let mut spec = spec(sb, task, &fixed, None)?;
    let retries = task["maxRetries"].as_u64().unwrap_or(3).min(10);
    spec.restart = Restart::OnFailure(u32::try_from(retries).unwrap_or(3));
    spec.replicas = u32::try_from(count).unwrap_or(u32::MAX);
    spec.parallelism = execution["parallelism"]
        .as_u64()
        .and_then(|p| u32::try_from(p).ok())
        .unwrap_or(0);
    mcle_engine_compute::check(&spec)?;
    Ok(spec)
}
