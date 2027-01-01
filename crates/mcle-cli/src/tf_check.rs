//! `mcle tf check`: full Terraform verification pipeline against the emulator.
//!
//! Runs `init -> validate -> plan -> apply -> plan -detailed-exitcode (must be empty)
//! -> [terraform test] -> destroy -> assert empty` in one emulator session, outputting
//! plan JSON, resource-type coverage, IAM audit findings, and JUnit XML.

use clap::Parser;
use mcle_gateway::Gateway;
use mcle_persist::Snapshot;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;

#[derive(Parser, Debug, Clone)]
#[command(
    name = "mcle tf check",
    about = "Run init -> validate -> plan -> apply -> idempotency plan -> [test] -> destroy -> assert-empty"
)]
pub struct CheckArgs {
    /// Working directory containing the Terraform root module (default: current directory).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Keep resources after apply instead of running destroy and asserting empty state.
    #[arg(long)]
    pub keep: bool,
    /// Export emulator state snapshot to this file after apply (before destroy).
    #[arg(long)]
    pub export_state: Option<PathBuf>,
    /// Skip `terraform init`.
    #[arg(long)]
    pub no_init: bool,
    /// Run `terraform test` after the idempotency plan (auto-enabled when *.tftest.hcl exists).
    #[arg(long)]
    pub test: bool,
    /// Skip `terraform test` even when *.tftest.hcl files are present.
    #[arg(long)]
    pub no_test: bool,
    /// Do not fail if emulator state has leftover keys after `terraform destroy`.
    #[arg(long)]
    pub allow_non_empty: bool,
    /// Pass `-var <key=value>` to plan/apply/destroy (repeatable).
    #[arg(long = "var")]
    pub vars: Vec<String>,
    /// Pass `-var-file=<path>` to plan/apply/destroy (repeatable).
    #[arg(long = "var-file")]
    pub var_files: Vec<PathBuf>,
    /// Override `--iam` (off | audit | enforce) when placed after `check`.
    #[arg(long)]
    pub iam: Option<String>,
    /// Override `--strict` (L1 | L2) when placed after `check`.
    #[arg(long)]
    pub strict: Option<String>,
    /// Override `--artifacts-dir` when placed after `check`.
    #[arg(long)]
    pub artifacts_dir: Option<PathBuf>,
    /// Override `--artifacts` (on-failure | always) when placed after `check`.
    #[arg(long)]
    pub artifacts: Option<String>,
    /// Override `--terraform` binary when placed after `check`.
    #[arg(long)]
    pub terraform: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StepResult {
    pub name: String,
    pub passed: bool,
    pub duration_ms: u64,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CheckReport {
    pub passed: bool,
    pub steps: Vec<StepResult>,
    pub resource_types: BTreeMap<String, usize>,
    pub iam_findings: usize,
    pub leaked_keys: Vec<String>,
}

impl CheckReport {
    pub fn to_json(&self) -> Value {
        let steps: Vec<Value> = self
            .steps
            .iter()
            .map(|s| {
                let mut m = serde_json::Map::new();
                m.insert("name".into(), json!(s.name));
                m.insert("passed".into(), json!(s.passed));
                m.insert("duration_ms".into(), json!(s.duration_ms));
                if let Some(msg) = &s.message {
                    m.insert("message".into(), json!(msg));
                }
                Value::Object(m)
            })
            .collect();
        json!({
            "passed": self.passed,
            "steps": steps,
            "resource_types": self.resource_types,
            "iam_findings": self.iam_findings,
            "leaked_keys": self.leaked_keys,
        })
    }
}

pub fn has_tf_tests(dir: &Path) -> bool {
    let check_dir = |d: &Path| {
        std::fs::read_dir(d)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name();
                let s = n.to_string_lossy();
                s.ends_with(".tftest.hcl") || s.ends_with(".tftest.json")
            })
    };
    check_dir(dir) || check_dir(&dir.join("tests"))
}

pub fn snapshot_keys(snap: &Snapshot) -> BTreeSet<(String, String, String)> {
    let mut out = BTreeSet::new();
    for p in &snap.partitions {
        for k in p.entries.keys() {
            out.insert((p.ns.clone(), p.sandbox.0.clone(), k.clone()));
        }
    }
    out
}

/// Extract `(bucket, object_key)` for a configured Terraform S3 backend from
/// `.terraform/terraform.tfstate` (accounting for non-default workspaces in
/// `.terraform/environment`).
pub fn s3_backend_state_object(work_dir: &Path) -> Option<(String, String)> {
    let tfstate = work_dir.join(".terraform/terraform.tfstate");
    let raw = std::fs::read_to_string(tfstate).ok()?;
    let doc: Value = serde_json::from_str(&raw).ok()?;
    let backend = doc.get("backend")?;
    if backend.get("type").and_then(Value::as_str) != Some("s3") {
        return None;
    }
    let cfg = backend.get("config")?;
    let bucket = cfg
        .get("bucket")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let key = cfg
        .get("key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let ws = std::fs::read_to_string(work_dir.join(".terraform/environment"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "default");
    let full_key = match ws {
        Some(w) => {
            let prefix = cfg
                .get("workspace_key_prefix")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("env:");
            format!(
                "{}/{w}/{}",
                prefix.trim_end_matches('/'),
                key.trim_start_matches('/')
            )
        }
        None => key.to_string(),
    };
    Some((bucket.to_string(), full_key))
}

fn is_ignored_s3_state_key(ns: &str, key: &str, ignored: Option<&(String, String)>) -> bool {
    let Some((bucket, state_key)) = ignored else {
        return false;
    };
    if ns != "objects" {
        return false;
    }
    let Some((bucket_part, obj_key)) = key.split_once('\0') else {
        return false;
    };
    let matches_bucket = bucket_part == bucket || bucket_part.ends_with(&format!("/{bucket}"));
    matches_bucket && obj_key == state_key
}

pub fn leaked_state_keys(
    baseline: &BTreeSet<(String, String, String)>,
    after: &Snapshot,
    ignored_s3_object: Option<&(String, String)>,
) -> Vec<String> {
    snapshot_keys(after)
        .difference(baseline)
        // `_aux.` namespaces hold counters and indexes, not resources.
        .filter(|(ns, _, _)| !ns.starts_with("_aux."))
        .filter(|(ns, _, k)| !is_ignored_s3_state_key(ns, k, ignored_s3_object))
        .map(|(ns, sb, k)| {
            if sb.is_empty() || sb == "default" {
                format!("{ns}/{k}")
            } else {
                format!("{sb}:{ns}/{k}")
            }
        })
        .collect()
}

pub fn resource_types_from_plan(plan_json: &Value) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let Some(changes) = plan_json.get("resource_changes").and_then(Value::as_array) else {
        return counts;
    };
    for rc in changes {
        let Some(ty) = rc.get("type").and_then(Value::as_str) else {
            continue;
        };
        *counts.entry(ty.to_string()).or_insert(0) += 1;
    }
    counts
}

pub fn render_junit(suite: &str, class: &str, steps: &[StepResult]) -> String {
    let failures = steps.iter().filter(|s| !s.passed).count();
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <testsuite name=\"{suite}\" tests=\"{}\" failures=\"{failures}\">\n",
        steps.len()
    );
    for s in steps {
        let secs = s.duration_ms as f64 / 1000.0;
        let name = xml_escape(&s.name);
        if s.passed {
            out.push_str(&format!(
                "  <testcase classname=\"{class}\" name=\"{name}\" time=\"{secs:.3}\"/>\n"
            ));
        } else {
            let msg = xml_escape(s.message.as_deref().unwrap_or("step failed"));
            out.push_str(&format!(
                "  <testcase classname=\"{class}\" name=\"{name}\" time=\"{secs:.3}\">\n\
                 \x20   <failure message=\"{msg}\"/>\n\
                 \x20 </testcase>\n"
            ));
        }
    }
    out.push_str("</testsuite>\n");
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn var_args(opts: &CheckArgs) -> Vec<String> {
    let mut out = Vec::new();
    for v in &opts.vars {
        out.push("-var".into());
        out.push(v.clone());
    }
    for f in &opts.var_files {
        out.push(format!("-var-file={}", f.display()));
    }
    out
}

async fn run_tf(
    terraform: &str,
    work_dir: &Path,
    env: &[(String, String)],
    args: &[String],
) -> Result<i32, String> {
    let mut cmd = tokio::process::Command::new(terraform);
    cmd.args(args)
        .current_dir(work_dir)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let status = cmd
        .status()
        .await
        .map_err(|e| format!("cannot run `{terraform}`: {e}"))?;
    Ok(status.code().unwrap_or(1))
}

async fn capture_tf(
    terraform: &str,
    work_dir: &Path,
    env: &[(String, String)],
    args: &[String],
) -> Result<(i32, Vec<u8>), String> {
    let mut cmd = tokio::process::Command::new(terraform);
    cmd.args(args)
        .current_dir(work_dir)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let out = cmd
        .output()
        .await
        .map_err(|e| format!("cannot run `{terraform}`: {e}"))?;
    Ok((out.status.code().unwrap_or(1), out.stdout))
}

pub struct PipelineOutcome {
    pub report: CheckReport,
    pub plan_json: Option<Vec<u8>>,
    pub exit_code: i32,
}

pub async fn run_pipeline(
    gw: &Gateway,
    terraform: &str,
    env: &[(String, String)],
    opts: &CheckArgs,
) -> PipelineOutcome {
    let work_dir = opts
        .dir
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let plan_file = std::env::temp_dir().join(format!(
        "mcle-tf-check-{}-{}.tfplan",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    let mut steps = Vec::new();
    let mut plan_json_bytes = None;
    let mut resource_types = BTreeMap::new();
    let mut leaked_keys = Vec::new();
    let mut exit_code = 0;

    let mut run_step = |name: &str, passed: bool, started: Instant, msg: Option<String>| {
        let duration_ms = started.elapsed().as_millis() as u64;
        if let Some(m) = &msg {
            eprintln!("mcle tf check: {name}: {m}");
        }
        steps.push(StepResult {
            name: name.into(),
            passed,
            duration_ms,
            message: msg,
        });
    };

    // 1. init
    if !opts.no_init {
        eprintln!("mcle tf check: init");
        let t = Instant::now();
        let args = vec!["init".into(), "-input=false".into()];
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("init", true, t, None),
            Ok(c) => {
                run_step("init", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("init", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // 2. validate
    if exit_code == 0 {
        eprintln!("mcle tf check: validate");
        let t = Instant::now();
        let args = vec!["validate".into()];
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("validate", true, t, None),
            Ok(c) => {
                run_step("validate", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("validate", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // Capture baseline state after init/validate (before apply).
    let baseline = snapshot_keys(&mcle_persist::export(&*gw.host().state));

    // 3. plan
    if exit_code == 0 {
        eprintln!("mcle tf check: plan");
        let t = Instant::now();
        let mut args = vec![
            "plan".into(),
            "-input=false".into(),
            format!("-out={}", plan_file.display()),
        ];
        args.extend(var_args(opts));
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => {
                run_step("plan", true, t, None);
                let show_t = Instant::now();
                let show_args = vec![
                    "show".into(),
                    "-json".into(),
                    plan_file.display().to_string(),
                ];
                match capture_tf(terraform, &work_dir, env, &show_args).await {
                    Ok((0, bytes)) => match serde_json::from_slice::<Value>(&bytes) {
                        Ok(val) => {
                            resource_types = resource_types_from_plan(&val);
                            plan_json_bytes = Some(bytes);
                            run_step("plan-json", true, show_t, None);
                        }
                        Err(e) => {
                            run_step(
                                "plan-json",
                                false,
                                show_t,
                                Some(format!("invalid plan JSON: {e}")),
                            );
                            exit_code = 1;
                        }
                    },
                    Ok((c, _)) => {
                        run_step(
                            "plan-json",
                            false,
                            show_t,
                            Some(format!("terraform show -json exited with code {c}")),
                        );
                        exit_code = c;
                    }
                    Err(e) => {
                        run_step("plan-json", false, show_t, Some(e));
                        exit_code = 1;
                    }
                }
            }
            Ok(c) => {
                run_step("plan", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("plan", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // 4. apply
    if exit_code == 0 {
        eprintln!("mcle tf check: apply");
        let t = Instant::now();
        let args = vec![
            "apply".into(),
            "-input=false".into(),
            "-auto-approve".into(),
            plan_file.display().to_string(),
        ];
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("apply", true, t, None),
            Ok(c) => {
                run_step("apply", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("apply", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // 5. idempotency plan (must be empty -> exit 0; exit 2 means drift)
    if exit_code == 0 {
        eprintln!("mcle tf check: plan (idempotency)");
        let t = Instant::now();
        let mut args = vec![
            "plan".into(),
            "-input=false".into(),
            "-detailed-exitcode".into(),
        ];
        args.extend(var_args(opts));
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("plan-idempotency", true, t, None),
            Ok(2) => {
                run_step(
                    "plan-idempotency",
                    false,
                    t,
                    Some("non-empty plan after apply (drift detected, exit code 2)".into()),
                );
                exit_code = 2;
            }
            Ok(c) => {
                run_step(
                    "plan-idempotency",
                    false,
                    t,
                    Some(format!("exited with code {c}")),
                );
                exit_code = c;
            }
            Err(e) => {
                run_step("plan-idempotency", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // 6. optional terraform test
    let should_test = !opts.no_test && (opts.test || has_tf_tests(&work_dir));
    if exit_code == 0 && should_test {
        eprintln!("mcle tf check: test");
        let t = Instant::now();
        let mut args = vec!["test".into()];
        args.extend(var_args(opts));
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("test", true, t, None),
            Ok(c) => {
                run_step("test", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("test", false, t, Some(e));
                exit_code = 1;
            }
        }
    }

    // Export state before destroy if requested.
    if exit_code == 0 {
        if let Some(export_path) = &opts.export_state {
            eprintln!("mcle tf check: export-state");
            let t = Instant::now();
            let res: Result<(), String> = (|| {
                if let Some(parent) = export_path.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("creating {}: {e}", parent.display()))?;
                }
                let snap = mcle_persist::export(&*gw.host().state);
                let bytes = serde_json::to_vec_pretty(&snap)
                    .map_err(|e| format!("serializing state: {e}"))?;
                std::fs::write(export_path, bytes)
                    .map_err(|e| format!("writing {}: {e}", export_path.display()))
            })();
            match res {
                Ok(()) => run_step("export-state", true, t, None),
                Err(e) => {
                    run_step("export-state", false, t, Some(e));
                    exit_code = 1;
                }
            }
        }
    }

    // 7. destroy + assert-empty (unless --keep)
    if exit_code == 0 && !opts.keep {
        eprintln!("mcle tf check: destroy");
        let t = Instant::now();
        let mut args = vec![
            "destroy".into(),
            "-input=false".into(),
            "-auto-approve".into(),
        ];
        args.extend(var_args(opts));
        match run_tf(terraform, &work_dir, env, &args).await {
            Ok(0) => run_step("destroy", true, t, None),
            Ok(c) => {
                run_step("destroy", false, t, Some(format!("exited with code {c}")));
                exit_code = c;
            }
            Err(e) => {
                run_step("destroy", false, t, Some(e));
                exit_code = 1;
            }
        }

        if exit_code == 0 {
            eprintln!("mcle tf check: assert-empty");
            let t = Instant::now();
            let after = mcle_persist::export(&*gw.host().state);
            let ignored_s3 = s3_backend_state_object(&work_dir);
            leaked_keys = leaked_state_keys(&baseline, &after, ignored_s3.as_ref());
            if leaked_keys.is_empty() || opts.allow_non_empty {
                run_step("assert-empty", true, t, None);
            } else {
                let preview = leaked_keys
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                run_step(
                    "assert-empty",
                    false,
                    t,
                    Some(format!(
                        "{} leftover state key(s) after destroy: {preview}",
                        leaked_keys.len()
                    )),
                );
                exit_code = 1;
            }
        }
    }

    let _ = std::fs::remove_file(&plan_file);
    let iam_findings = gw.iam().findings().len();
    let passed = exit_code == 0 && steps.iter().all(|s| s.passed);
    PipelineOutcome {
        report: CheckReport {
            passed,
            steps,
            resource_types,
            iam_findings,
            leaked_keys,
        },
        plan_json: plan_json_bytes,
        exit_code,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use mcle_sdk::host::StatePartition;
    use mcle_sdk::SandboxId;
    use serde_json::json;

    #[test]
    fn counts_resource_types_from_plan_json() {
        let plan = json!({
            "resource_changes": [
                { "type": "aws_s3_bucket", "change": { "actions": ["create"] } },
                { "type": "aws_s3_bucket", "change": { "actions": ["create"] } },
                { "type": "aws_kms_key", "change": { "actions": ["create"] } }
            ]
        });
        let counts = resource_types_from_plan(&plan);
        assert_eq!(counts.get("aws_s3_bucket"), Some(&2));
        assert_eq!(counts.get("aws_kms_key"), Some(&1));
    }

    #[test]
    fn detects_leaked_state_keys() {
        let base = Snapshot {
            format: mcle_persist::FORMAT.into(),
            mcle_version: "0.1.0".into(),
            partitions: vec![StatePartition {
                ns: "s3".into(),
                sandbox: SandboxId::default(),
                entries: BTreeMap::from([("bucket/preexisting".into(), json!({}))]),
            }],
        };
        let after = Snapshot {
            format: mcle_persist::FORMAT.into(),
            mcle_version: "0.1.0".into(),
            partitions: vec![StatePartition {
                ns: "s3".into(),
                sandbox: SandboxId::default(),
                entries: BTreeMap::from([
                    ("bucket/preexisting".into(), json!({})),
                    ("bucket/leaked".into(), json!({})),
                ]),
            }],
        };
        let leaks = leaked_state_keys(&snapshot_keys(&base), &after, None);
        assert_eq!(leaks, vec!["s3/bucket/leaked"]);
    }

    #[test]
    fn excludes_only_s3_backend_state_object_from_leaks() {
        let base = Snapshot {
            format: mcle_persist::FORMAT.into(),
            mcle_version: "0.1.0".into(),
            partitions: vec![],
        };
        let after = Snapshot {
            format: mcle_persist::FORMAT.into(),
            mcle_version: "0.1.0".into(),
            partitions: vec![StatePartition {
                ns: "objects".into(),
                sandbox: SandboxId::default(),
                entries: BTreeMap::from([
                    (
                        "000000000000/tfstate\0app/terraform.tfstate".into(),
                        json!({}),
                    ),
                    ("000000000000/tfstate\0other/file.txt".into(), json!({})),
                ]),
            }],
        };
        let ignored = ("tfstate".to_string(), "app/terraform.tfstate".to_string());
        let leaks = leaked_state_keys(&snapshot_keys(&base), &after, Some(&ignored));
        assert_eq!(leaks, vec!["objects/000000000000/tfstate\0other/file.txt"]);
    }

    #[test]
    fn renders_junit_xml() {
        let r = CheckReport {
            passed: false,
            steps: vec![
                StepResult {
                    name: "init".into(),
                    passed: true,
                    duration_ms: 120,
                    message: None,
                },
                StepResult {
                    name: "plan-idempotency".into(),
                    passed: false,
                    duration_ms: 45,
                    message: Some("drift <2>".into()),
                },
            ],
            resource_types: BTreeMap::new(),
            iam_findings: 0,
            leaked_keys: vec![],
        };
        let xml = render_junit("mcle-tf-check", "mcle.tf.check", &r.steps);
        assert!(xml.contains("tests=\"2\" failures=\"1\""));
        assert!(xml.contains("drift &lt;2&gt;"));
    }
}
