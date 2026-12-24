//! Seeding through the management API (`/_mcle/seed`, `/_mcle/reset?init=1`).

use crate::seed;
use anyhow::{bail, Context, Result};
use mcle_gateway::{Gateway, Provisioner};
use mcle_sdk::SandboxId;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Weak;

pub struct StartupHooks {
    pub gateway: Weak<Gateway>,
    pub base_url: String,
    pub env: Vec<(String, String)>,
    pub state_import: Option<PathBuf>,
    pub seed_file: Option<PathBuf>,
    pub init_dir: Option<PathBuf>,
    /// Held while init runs, so a hook that asks for init again fails instead of looping.
    pub running: tokio::sync::Mutex<()>,
}

#[async_trait::async_trait]
impl Provisioner for StartupHooks {
    async fn seed(&self, doc: &str, sandbox: &SandboxId) -> Result<(), String> {
        let apply = async {
            let doc = parse(doc)?;
            seed::apply_seed_value(&self.base_url, &doc, Some(&sandbox.0)).await
        };
        apply.await.map_err(|e| format!("{e:#}"))
    }

    async fn init(&self, sandbox: Option<&SandboxId>) -> Result<Vec<String>, String> {
        let Ok(_guard) = self.running.try_lock() else {
            return Err("init is already running".into());
        };
        self.run_init(sandbox).await.map_err(|e| format!("{e:#}"))
    }
}

impl StartupHooks {
    /// A sandbox gets the declarative seeds only: snapshots carry their own sandboxes and
    /// scripts cannot be confined to one.
    async fn run_init(&self, sandbox: Option<&SandboxId>) -> Result<Vec<String>> {
        let gw = self.gateway.upgrade().context("shutting down")?;
        let id = sandbox.map(|s| s.0.as_str());
        let mut skipped = Vec::new();
        if let Some(p) = &self.state_import {
            match id {
                Some(_) => skipped.push(p.display().to_string()),
                None => {
                    gw.import_snapshot(crate::read_json(p)?)?;
                }
            }
        }
        if let Some(p) = &self.seed_file {
            seed::apply_seed_file(&self.base_url, p, id).await?;
        }
        if let Some(dir) = &self.init_dir {
            if id.is_none() {
                seed::run_init_dir(&gw, &self.base_url, &self.env, dir).await?;
            } else {
                for (name, path) in seed::init_hooks(dir)? {
                    if seed::is_seed_hook(&name) {
                        seed::apply_seed_file(&self.base_url, &path, id).await?;
                    } else if seed::is_snapshot_hook(&name) || name.ends_with(".sh") {
                        skipped.push(path.display().to_string());
                    }
                }
            }
        }
        Ok(skipped)
    }
}

/// Parses a seed document sent over HTTP, rejecting what seeding would silently ignore.
fn parse(text: &str) -> Result<Value> {
    let doc: Value = if text.trim_start().starts_with('{') {
        serde_json::from_str(text).context("parsing JSON seed")?
    } else {
        seed::parse_yaml(text).context("parsing YAML seed")?
    };
    let Some(top) = doc.as_object().filter(|o| !o.is_empty()) else {
        bail!("the seed document is empty or not an object");
    };
    for (key, value) in top {
        match key.as_str() {
            "aws" => {
                let Some(aws) = value.as_object() else {
                    bail!("`aws` must be an object");
                };
                for (k, v) in aws {
                    let known = ["buckets", "secrets", "parameters", "queues", "topics"];
                    if !known.contains(&k.as_str()) || !v.is_array() {
                        bail!("unsupported seed key `aws.{k}`");
                    }
                }
            }
            "ai" => {
                let known = value
                    .as_object()
                    .is_some_and(|o| o.iter().all(|(k, v)| k == "rules" && v.is_array()));
                if !known {
                    bail!("`ai` takes a `rules` list only");
                }
            }
            "requests" => {
                let Some(requests) = value.as_array() else {
                    bail!("`requests` must be a list");
                };
                let internal = requests.iter().any(|r| {
                    let path = r.get("path").and_then(Value::as_str).unwrap_or("/");
                    path.trim_start_matches('/').starts_with("_mcle")
                });
                if internal {
                    bail!("seed requests cannot call /_mcle");
                }
            }
            _ => bail!("unsupported seed key `{key}`"),
        }
    }
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_what_would_be_ignored() {
        assert!(parse("aws:\n  queues:\n    - jobs\n").is_ok());
        for bad in [
            "",
            "[]",
            "{}",
            r#"{"azure": {}}"#,
            r#"{"aws": {"tables": []}}"#,
            r#"{"ai": {"models": []}}"#,
            r#"{"requests": [{"path": "/_mcle/reset"}]}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
