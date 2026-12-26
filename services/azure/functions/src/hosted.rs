//! Workers that need the Azure Functions host (Java, .NET, PowerShell, custom handlers) run it in
//! a container with `--sidecars`, from an image the user names. Requests are forwarded to it.

use crate::{AzureFunctions, CODE_NS};
use bytes::Bytes;
use mcle_engine_compute::{ingress, Compute, ComputeEngine, ContainerDef, Restart, WorkloadSpec};
use mcle_runtime::{container, Flavor, Functions, Invocation, AZURE_HOST_WORKERS};
use mcle_sdk::crud::CrudRecord;
use mcle_sdk::traits::{ContainerSpec, ImageRef, Limits, Mount};
use mcle_sdk::{CloudError, OpInput, OpOutput, RequestContext, SandboxId};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Where the host images listen, unless `WEBSITES_PORT` says otherwise.
const PORT: u16 = 80;
const ROOT: &str = "/home/site/wwwroot";
const SECRETS: &str = "/azure-functions-host/Secrets";

/// One running function app.
pub(crate) struct App {
    revision: String,
    /// The key MCLE's requests carry, so that the host's own key checks pass.
    key: String,
    secrets: PathBuf,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.secrets);
    }
}

/// Apps by compute key. The lock is held while one is set up.
#[derive(Default)]
pub(crate) struct Apps(Arc<tokio::sync::Mutex<HashMap<(String, String), App>>>);

/// Whether a path reaches the host's own APIs, which MCLE's master key would open.
fn reserved(path: &str) -> bool {
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' {
            decoded.push(b);
            continue;
        }
        let hex = [bytes.next(), bytes.next()];
        let value = hex
            .iter()
            .map(|h| h.and_then(|h| char::from(h).to_digit(16)))
            .try_fold(0, |n, d| d.map(|d| n * 16 + d));
        match value.and_then(|v| u8::try_from(v).ok()) {
            Some(v) => decoded.push(v),
            None => return true,
        }
    }
    let decoded = String::from_utf8_lossy(&decoded).to_ascii_lowercase();
    let mut segments = decoded.split(['/', '\\']).filter(|s| !s.is_empty());
    let first = segments.clone().next().unwrap_or_default();
    matches!(first, "admin" | "runtime") || segments.any(|s| s == "." || s == "..")
}

fn failed(status: u16, message: String) -> OpOutput {
    OpOutput::json_status(status, serde_json::json!({"error": message}))
}

impl AzureFunctions {
    /// The host's answer, or `None` for an app that runs as a process.
    pub(crate) async fn hosted(
        &self,
        ctx: &RequestContext,
        site: &CrudRecord,
        input: &OpInput,
        worker: &str,
        code: &[u8],
        settings: &BTreeMap<String, String>,
    ) -> Option<Result<OpOutput, CloudError>> {
        let functions = Functions::of(&self.host);
        if !AZURE_HOST_WORKERS.contains(&worker) || !functions.may_use_containers() {
            return None;
        }
        let containers = functions.containers()?;
        let Some(image) = containers.azure_host_image(worker) else {
            return Some(Err(CloudError::not_implemented(
                "functions",
                &format!(
                    "the {worker} worker needs the Azure Functions host image: name one in {}",
                    mcle_runtime::image_variable(&format!("azure-{worker}"))
                ),
            )));
        };
        let path = input.path.split('?').next().unwrap_or_default();
        if reserved(path) {
            return Some(Ok(failed(404, "Not found".into())));
        }
        let timeout = containers.start_timeout();
        let port = settings
            .get("WEBSITES_PORT")
            .and_then(|p| p.parse().ok())
            .filter(|p| *p != 0)
            .unwrap_or(PORT);
        let key = format!("azurefunc|{}", site.id.to_ascii_lowercase());
        let master = match self
            .ensure(ctx, site, &key, worker, image, port, code, settings)
            .await
        {
            Ok(master) => master,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(self
            .forward(&ctx.sandbox, &key, port, input, path, &master, timeout)
            .await))
    }

    /// Starts the app's host, or replaces it after a deployment or a settings change, and returns
    /// its master key.
    #[allow(clippy::too_many_arguments)]
    async fn ensure(
        &self,
        ctx: &RequestContext,
        site: &CrudRecord,
        key: &str,
        worker: &str,
        image: &str,
        port: u16,
        code: &[u8],
        settings: &BTreeMap<String, String>,
    ) -> Result<String, CloudError> {
        let sb = &ctx.sandbox;
        let mut env: BTreeMap<String, String> = settings
            .iter()
            .filter(|(k, _)| k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        for (k, v) in [
            ("FUNCTIONS_WORKER_RUNTIME", worker.to_string()),
            ("ASPNETCORE_URLS", format!("http://+:{port}")),
            ("WEBSITE_SITE_NAME", site.name.clone()),
            (
                "WEBSITE_HOSTNAME",
                format!("{}.azurewebsites.net", site.name),
            ),
            ("AzureWebJobsScriptRoot", ROOT.to_string()),
            ("AzureWebJobsSecretStorageType", "files".to_string()),
            (
                "AzureFunctionsJobHost__Logging__Console__IsEnabled",
                "true".to_string(),
            ),
        ] {
            env.insert(k.to_string(), v);
        }
        let mut hash = Sha256::new();
        hash.update((code.len() as u64).to_le_bytes());
        hash.update(code);
        for (k, v) in &env {
            hash.update(format!("{k}={v}\0"));
        }
        hash.update(image);
        let revision: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();

        let compute = Compute::of(&self.host);
        let mut apps = self.hosted.0.lock().await;
        let at = (sb.0.clone(), key.to_string());
        if let Some(app) = apps.get(&at) {
            if app.revision == revision && compute.status(sb, key).is_some() {
                return Ok(app.key.clone());
            }
        }
        let inv = Invocation {
            function: format!("{}|{}", sb.0, site.id.to_ascii_lowercase()),
            arn: site.id.clone(),
            request_id: String::new(),
            runtime: worker.to_string(),
            handler: String::new(),
            flavor: Flavor::Azure,
            code: Bytes::copy_from_slice(code),
            files: Vec::new(),
            env: BTreeMap::new(),
            timeout: Duration::from_secs(300),
            payload: Bytes::new(),
            client_context: None,
            memory_mb: 0,
            image: None,
        };
        let code_dir = Functions::of(&self.host)
            .code_dir(&inv)
            .map_err(CloudError::internal)?;
        let secrets =
            container::scratch("mcle-azfn").map_err(|e| CloudError::internal(e.to_string()))?;
        let master = self.host.ids.alnum(48);
        let app = App {
            revision: revision.clone(),
            key: master.clone(),
            secrets: secrets.clone(),
        };
        let keys = serde_json::json!({
            "masterKey": {"name": "master", "value": master, "encrypted": false},
            "functionKeys": [{"name": "default", "value": self.host.ids.alnum(48),
                "encrypted": false}],
            "systemKeys": [],
        });
        container::write_private(&secrets.join("host.json"), keys.to_string().as_bytes())
            .map_err(|e| CloudError::internal(e.to_string()))?;
        let spec = WorkloadSpec {
            containers: vec![ContainerDef {
                name: "host".into(),
                spec: ContainerSpec {
                    image: ImageRef {
                        reference: image.to_string(),
                        auth: None,
                    },
                    env,
                    limits: Limits {
                        memory_mb: 1536,
                        cpus: 1,
                        pids: 1024,
                    },
                    ..Default::default()
                },
                essential: true,
                user: None,
                mounts: vec![
                    Mount {
                        source: code_dir,
                        target: ROOT.into(),
                        read_only: true,
                    },
                    Mount {
                        source: secrets,
                        target: SECRETS.into(),
                        read_only: false,
                    },
                ],
            }],
            replicas: 1,
            ingress_port: Some(port),
            restart: Restart::Always,
            revision,
            ..Default::default()
        };
        compute.apply(sb, key, spec).await?;
        let fresh = apps.insert(at, app).is_none();
        if fresh {
            self.watch(sb.clone(), site.id.clone(), key.to_string());
        }
        Ok(master)
    }

    /// Removes the host once its app is deleted or stopped, or a reset took its container.
    fn watch(&self, sb: SandboxId, site: String, key: String) {
        let (host, apps) = (self.host.clone(), self.hosted.0.clone());
        let sites = mcle_engine_crud::CrudEngine::new(&host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let compute = Compute::of(&host);
                let wanted = sites
                    .list(&sb, "site", "/")
                    .into_iter()
                    .any(|r| r.id == site && r.body["properties"]["state"] != "Stopped")
                    && host
                        .state
                        .get(CODE_NS, &sb, &site.to_ascii_lowercase())
                        .is_some();
                let mut apps = apps.lock().await;
                if !wanted || compute.status(&sb, &key).is_none() {
                    compute.delete(&sb, &key).await;
                    apps.remove(&(sb.0.clone(), key));
                    return;
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    async fn forward(
        &self,
        sb: &SandboxId,
        key: &str,
        port: u16,
        input: &OpInput,
        path: &str,
        master: &str,
        timeout: Duration,
    ) -> OpOutput {
        let compute = Compute::of(&self.host);
        let deadline = Instant::now() + timeout;
        let Some(to) = compute.upstream(sb, key, Some(port), timeout).await else {
            let why = compute.status(sb, key).and_then(|s| s.failure);
            return failed(
                503,
                format!(
                    "The Functions host did not start: {}",
                    why.unwrap_or_default()
                ),
            );
        };
        // The host listens before it has read the functions.
        let probe = OpInput {
            method: "GET".into(),
            headers: vec![
                ("host".into(), "localhost".into()),
                ("x-functions-key".into(), master.into()),
            ],
            ..Default::default()
        };
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let out = ingress::forward(to, &probe, "/admin/host/status", left).await;
            let running = out.status == 200
                && matches!(&out.body, mcle_sdk::io::Body::Bytes { data, .. }
                    if serde_json::from_slice::<serde_json::Value>(data)
                        .is_ok_and(|v| v["state"] == "Running"));
            if running {
                break;
            }
            if Instant::now() > deadline {
                let why = compute.status(sb, key).and_then(|s| s.failure);
                return failed(
                    503,
                    format!(
                        "The Functions host was not ready: {}",
                        why.unwrap_or_else(|| format!("status {}", out.status))
                    ),
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let mut sent = input.clone();
        sent.headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("x-functions-key"));
        sent.headers.push(("x-functions-key".into(), master.into()));
        ingress::forward(to, &sent, path, Duration::from_secs(10)).await
    }
}

#[cfg(test)]
mod tests {
    use super::reserved;

    #[test]
    fn the_hosts_own_apis_cannot_be_reached() {
        for path in [
            "/admin/host/status",
            "//ADMIN/x",
            "/%61dmin/host",
            "/api/../admin",
            "/api/%2e%2e/admin",
            "/runtime/webhooks/x",
            "\\admin",
            "/%zz",
        ] {
            assert!(reserved(path), "{path}");
        }
        for path in ["/api/hello", "/api/admin", "/hello.json", "/"] {
            assert!(!reserved(path), "{path}");
        }
    }
}
