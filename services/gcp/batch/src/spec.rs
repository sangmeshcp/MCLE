//! What of a `Job` MCLE runs, and the container of each of its tasks.

use mcle_cloud_gcp::aip::invalid;
use mcle_engine_compute::{app, Restart, WorkloadSpec};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

pub(crate) const MAX_TASKS: u64 = 1000;
const DEFAULT_RUN: u64 = 7 * 24 * 3600;

fn unsupported(what: &str) -> CloudError {
    invalid(format!("MCLE does not support {what}."))
}

/// Whether a member says something: absent, empty and false do not.
fn set(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty() && s != "0",
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn refuse(of: &Value, members: &[(&str, &str)]) -> Result<(), CloudError> {
    match members.iter().find(|(m, _)| set(&of[*m])) {
        Some((_, what)) => Err(unsupported(what)),
        None => Ok(()),
    }
}

/// An `int64` member, which JSON carries as a string.
fn int(v: &Value, name: &str) -> Result<Option<u64>, CloudError> {
    let parsed = match v {
        Value::Null => return Ok(None),
        Value::String(s) => s.parse().ok(),
        other => other.as_u64(),
    };
    parsed
        .map(Some)
        .ok_or_else(|| invalid(format!("{name} must be a whole number.")))
}

/// A duration such as `30s`.
fn duration(v: &Value, name: &str) -> Result<Option<Duration>, CloudError> {
    let Some(text) = v.as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    text.strip_suffix('s')
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0 && *s < 1e9)
        .map(|s| Some(Duration::from_secs_f64(s)))
        .ok_or_else(|| invalid(format!("{name} must be a positive duration such as `60s`.")))
}

fn variables(into: &mut BTreeMap<String, String>, environment: &Value) -> Result<(), CloudError> {
    refuse(
        environment,
        &[
            ("secretVariables", "secret variables"),
            ("encryptedVariables", "encrypted variables"),
        ],
    )?;
    for (k, v) in environment["variables"].as_object().into_iter().flatten() {
        let v = v
            .as_str()
            .ok_or_else(|| invalid("Environment variables are strings."))?;
        into.insert(k.clone(), v.to_string());
    }
    Ok(())
}

fn group(job: &Value) -> &Value {
    &job["taskGroups"][0]
}

pub(crate) fn task_count(job: &Value) -> u64 {
    int(&group(job)["taskCount"], "taskCount")
        .ok()
        .flatten()
        .unwrap_or(1)
        .max(1)
}

/// How many tasks run at once.
pub(crate) fn parallelism(job: &Value) -> u64 {
    if group(job)["schedulingPolicy"] == "IN_ORDER" {
        return 1;
    }
    let most = u64::from(mcle_engine_compute::MAX_REPLICAS);
    match int(&group(job)["parallelism"], "parallelism") {
        Ok(Some(n)) if n > 0 => n.min(most),
        _ => task_count(job).min(most),
    }
}

pub(crate) fn max_retries(job: &Value) -> u64 {
    group(job)["taskSpec"]["maxRetryCount"]
        .as_u64()
        .unwrap_or(0)
}

/// The longest one attempt may take.
pub(crate) fn time_limit(job: &Value) -> Duration {
    let task = &group(job)["taskSpec"];
    let whole = duration(&task["maxRunDuration"], "maxRunDuration")
        .ok()
        .flatten()
        .unwrap_or(Duration::from_secs(DEFAULT_RUN));
    let runnable = duration(&task["runnables"][0]["timeout"], "timeout")
        .ok()
        .flatten();
    runnable.map_or(whole, |r| r.min(whole))
}

pub(crate) fn ignores_exit(job: &Value) -> bool {
    group(job)["taskSpec"]["runnables"][0]["ignoreExitStatus"] == true
}

/// Whether a failed attempt that ended with `code` is tried again, retries permitting.
pub(crate) fn retries(job: &Value, code: i32) -> bool {
    let policy = &group(job)["taskSpec"]["lifecyclePolicies"][0];
    let listed = policy["actionCondition"]["exitCodes"]
        .as_array()
        .is_some_and(|codes| codes.iter().any(|c| c.as_i64() == Some(code.into())));
    match policy["action"].as_str() {
        Some("RETRY_TASK") => listed,
        Some("FAIL_TASK") => !listed,
        _ => true,
    }
}

pub(crate) fn logs_to_cloud_logging(job: &Value) -> bool {
    job["logsPolicy"]["destination"] == "CLOUD_LOGGING"
}

pub(crate) fn check(job: &Value) -> Result<(), CloudError> {
    refuse(
        job,
        &[
            ("notifications", "job notifications"),
            ("priority", "job priority"),
        ],
    )?;
    let logs = job["logsPolicy"]["destination"]
        .as_str()
        .unwrap_or_default();
    if !["", "DESTINATION_UNSPECIFIED", "CLOUD_LOGGING"].contains(&logs)
        || set(&job["logsPolicy"]["logsPath"])
    {
        return Err(unsupported("logs written to a path"));
    }
    for instance in job["allocationPolicy"]["instances"]
        .as_array()
        .into_iter()
        .flatten()
    {
        refuse(instance, &[("installGpuDrivers", "GPUs")])?;
        refuse(&instance["policy"], &[("accelerators", "GPUs")])?;
    }
    let groups = job["taskGroups"].as_array().map(Vec::as_slice);
    let Some([group]) = groups else {
        return Err(invalid("A job has exactly one task group."));
    };
    refuse(
        group,
        &[
            ("requireHostsFile", "host files"),
            ("permissiveSsh", "SSH between tasks"),
            ("runAsNonRoot", "runAsNonRoot"),
            ("taskCountPerNode", "taskCountPerNode"),
        ],
    )?;
    let count = int(&group["taskCount"], "taskCount")?.unwrap_or(1);
    if count > MAX_TASKS {
        return Err(invalid(format!(
            "MCLE runs at most {MAX_TASKS} tasks in a job."
        )));
    }
    int(&group["parallelism"], "parallelism")?;
    if let Some(all) = group["taskEnvironments"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        if all.len() as u64 != count.max(1) {
            return Err(invalid("taskEnvironments needs one entry for each task."));
        }
        for e in all {
            variables(&mut BTreeMap::new(), e)?;
        }
    }
    let task = &group["taskSpec"];
    refuse(task, &[("volumes", "volumes")])?;
    if task["maxRetryCount"].as_u64().unwrap_or(0) > 10 {
        return Err(invalid("maxRetryCount is at most 10."));
    }
    duration(&task["maxRunDuration"], "maxRunDuration")?;
    variables(&mut BTreeMap::new(), &task["environment"])?;
    variables(
        &mut BTreeMap::new(),
        &serde_json::json!({"variables": task["environments"]}),
    )?;
    let policies = task["lifecyclePolicies"].as_array().map_or(0, Vec::len);
    if policies > 1 {
        return Err(unsupported("more than one lifecycle policy"));
    }
    if policies == 1 {
        let policy = &task["lifecyclePolicies"][0];
        let action = policy["action"].as_str().unwrap_or_default();
        if !["RETRY_TASK", "FAIL_TASK"].contains(&action)
            || !set(&policy["actionCondition"]["exitCodes"])
        {
            return Err(invalid(
                "A lifecycle policy needs an action and the exit codes it is for.",
            ));
        }
    }
    let Some([runnable]) = task["runnables"].as_array().map(Vec::as_slice) else {
        return Err(unsupported("anything but exactly one runnable in a task"));
    };
    refuse(
        runnable,
        &[
            ("script", "script runnables, which run on the VM"),
            ("barrier", "barriers"),
            ("background", "background runnables"),
            ("alwaysRun", "alwaysRun"),
        ],
    )?;
    duration(&runnable["timeout"], "timeout")?;
    variables(&mut BTreeMap::new(), &runnable["environment"])?;
    let container = &runnable["container"];
    if !set(&container["imageUri"]) {
        return Err(invalid("A runnable needs a container with an imageUri."));
    }
    refuse(
        container,
        &[
            ("options", "container options"),
            ("volumes", "container volumes"),
            ("username", "registry passwords"),
            ("password", "registry passwords"),
            ("blockExternalNetwork", "blockExternalNetwork"),
            ("enableImageStreaming", "image streaming"),
        ],
    )
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

fn google_registry(host: &str) -> bool {
    host == "gcr.io" || host.ends_with(".gcr.io") || host.ends_with("-docker.pkg.dev")
}

/// The container of one attempt of the task at `index` of the job `name`.
pub(crate) fn workload(
    sb: &SandboxId,
    name: &str,
    job: &Value,
    index: u64,
    attempt: u64,
) -> WorkloadSpec {
    let task = &group(job)["taskSpec"];
    let runnable = &task["runnables"][0];
    let mut env = BTreeMap::new();
    // Checked when the job was made.
    let all = [
        serde_json::json!({"variables": task["environments"]}),
        task["environment"].clone(),
        runnable["environment"].clone(),
        group(job)["taskEnvironments"][index as usize].clone(),
    ];
    for e in &all {
        let _ = variables(&mut env, e);
    }
    let project = name.split('/').nth(1).unwrap_or_default();
    for (k, v) in [
        ("BATCH_TASK_INDEX", index.to_string()),
        ("BATCH_TASK_COUNT", task_count(job).to_string()),
        ("BATCH_TASK_RETRY_ATTEMPT", attempt.to_string()),
        ("GOOGLE_CLOUD_PROJECT", project.to_string()),
    ] {
        env.insert(k.to_string(), v);
    }
    let resource = &task["computeResource"];
    let number = |v: &Value| int(v, "computeResource").ok().flatten().filter(|n| *n > 0);
    let limits = app::limits(
        number(&resource["memoryMib"]).unwrap_or(2000) << 20,
        number(&resource["cpuMilli"]).unwrap_or(2000) as f64 / 1000.0,
    );
    let container = &runnable["container"];
    let entrypoint = container["entrypoint"]
        .as_str()
        .filter(|e| !e.is_empty())
        .map(|e| vec![e.to_string()])
        .unwrap_or_default();
    let image = container["imageUri"].as_str().unwrap_or_default();
    WorkloadSpec {
        containers: vec![app::container(
            "task",
            mcle_engine_compute::image(sb, image, google_registry),
            entrypoint,
            strings(&container["commands"]),
            env,
            limits,
        )],
        replicas: 1,
        restart: Restart::Never,
        ..Default::default()
    }
}
