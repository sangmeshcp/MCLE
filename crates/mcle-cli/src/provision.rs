//! Seeding through the management API (`/_mcle/seed`, `/_mcle/reset?init=1`).

use crate::seed;
use anyhow::{bail, Context, Result};
use mcle_gateway::{Gateway, Provisioner};
use mcle_sdk::SandboxId;
use std::path::PathBuf;
use std::sync::Weak;

pub struct StartupHooks {
    pub gateway: Weak<Gateway>,
    pub base_url: String,
    /// The gateway's owner key.
    pub owner: String,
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
            let doc = seed::Document::parse(doc)?;
            if doc.empty {
                bail!("the seed document is empty");
            }
            if doc.calls_management_api() {
                bail!("seed requests cannot call /_mcle");
            }
            doc.apply(self.target(Some(&sandbox.0)), None).await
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
    pub fn target<'a>(&'a self, sandbox: Option<&'a str>) -> seed::Target<'a> {
        seed::Target {
            base_url: &self.base_url,
            owner: &self.owner,
            sandbox,
        }
    }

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
            seed::apply_file(self.target(id), p).await?;
        }
        if let Some(dir) = &self.init_dir {
            if id.is_none() {
                seed::run_init_dir(&gw, self.target(None), &self.env, dir).await?;
            } else {
                for (name, path) in seed::init_hooks(dir)? {
                    if seed::is_seed_hook(&name) {
                        seed::apply_file(self.target(id), &path).await?;
                    } else if seed::is_snapshot_hook(&name) || name.ends_with(".sh") {
                        skipped.push(path.display().to_string());
                    }
                }
            }
        }
        Ok(skipped)
    }
}
