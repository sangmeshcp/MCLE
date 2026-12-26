//! Functions in containers (RFC 0009): images, and zip runtimes the host cannot run.
//!
//! What they share with other containers is in [`crate::net`].

use crate::container::{self, CliBackend};
use crate::net::ContainerHost;
use crate::process::{Child, Launched, Launcher, Output, ProcessRuntime, Transport};
use crate::{FnError, FunctionImage, ImageProtocol, Invocation};
use mcle_sdk::traits::{ContainerSpec, ImageRef, Limits, Mount, Network};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// Runtimes with an AWS base image, as `(runtime, repository:tag)` under `public.ecr.aws`.
const AWS_IMAGES: &[(&str, &str)] = &[
    ("python3.9", "python:3.9"),
    ("python3.10", "python:3.10"),
    ("python3.11", "python:3.11"),
    ("python3.12", "python:3.12"),
    ("python3.13", "python:3.13"),
    ("python3.14", "python:3.14"),
    ("nodejs18.x", "nodejs:18"),
    ("nodejs20.x", "nodejs:20"),
    ("nodejs22.x", "nodejs:22"),
    ("nodejs24.x", "nodejs:24"),
    ("java8.al2", "java:8.al2"),
    ("java11", "java:11"),
    ("java17", "java:17"),
    ("java21", "java:21"),
    ("java25", "java:25"),
    ("dotnet8", "dotnet:8"),
    ("dotnet10", "dotnet:10"),
    ("ruby3.2", "ruby:3.2"),
    ("ruby3.3", "ruby:3.3"),
    ("ruby3.4", "ruby:3.4"),
    ("go1.x", "go:1"),
    ("provided", "provided:alami"),
    ("provided.al2", "provided:al2"),
    ("provided.al2023", "provided:al2023"),
];

/// The Azure Functions workers that need the Functions host image; Python and Node.js run as
/// processes.
pub const AZURE_HOST_WORKERS: [&str; 5] =
    ["custom", "dotnet", "dotnet-isolated", "java", "powershell"];

/// The variable that names the image for a runtime.
pub fn image_variable(runtime: &str) -> String {
    let name: String = runtime
        .chars()
        .take(64)
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("MCLE_RUNTIME_IMAGE_{name}")
}

fn on_path(program: &str) -> bool {
    if program.contains(std::path::MAIN_SEPARATOR) {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}

/// Whether process mode can run a zip function of this runtime.
pub(crate) fn host_can_run(runtime: &str) -> bool {
    let interpreter =
        |var: &str, default: &str| on_path(&std::env::var(var).unwrap_or_else(|_| default.into()));
    if runtime.starts_with("python") {
        interpreter("MCLE_PYTHON", "python3")
    } else if runtime.starts_with("node") {
        interpreter("MCLE_NODE", "node")
    } else {
        // A `bootstrap` is a Linux executable.
        cfg!(target_os = "linux") && (runtime.starts_with("provided") || runtime == "go1.x")
    }
}

/// How this instance runs function containers. Present only with `--sidecars`.
pub struct Containers {
    host: Arc<ContainerHost>,
    aws_images: bool,
    aws_notice: std::sync::Once,
    images: BTreeMap<String, String>,
    start_timeout: Duration,
}

impl Containers {
    /// `None` without `MCLE_SIDECARS`, when nothing here runs.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Result<Option<Containers>, String> {
        let Some(cli) = container::cli_setting(get("MCLE_SIDECARS")) else {
            return Ok(None);
        };
        let set = |k: &str| get(k).filter(|v| !v.is_empty());
        let egress = match set("MCLE_CONTAINER_EGRESS").as_deref() {
            None | Some("0" | "false") => false,
            Some("1" | "true") => true,
            Some(v) => return Err(format!("bad MCLE_CONTAINER_EGRESS `{v}` (use 1 or 0)")),
        };
        let pull_never = match set("MCLE_IMAGE_PULL").as_deref() {
            None | Some("missing") => false,
            Some("never") => true,
            Some(v) => return Err(format!("bad MCLE_IMAGE_PULL `{v}` (missing or never)")),
        };
        let aws_images = match set("MCLE_RUNTIME_IMAGES").as_deref() {
            None | Some("aws") => true,
            Some("none") => false,
            Some(v) => return Err(format!("bad MCLE_RUNTIME_IMAGES `{v}` (aws or none)")),
        };
        let kubernetes = match set("MCLE_KUBERNETES").as_deref() {
            None | Some("0" | "false") => false,
            Some("1" | "true") => true,
            Some(v) => return Err(format!("bad MCLE_KUBERNETES `{v}` (use 1 or 0)")),
        };
        if kubernetes {
            tracing::warn!(
                "--kubernetes runs a privileged container for each cluster: whoever administers \
                 a cluster can take control of this machine"
            );
        }
        let images = AWS_IMAGES
            .iter()
            .filter_map(|(r, _)| Some((r.to_string(), set(&image_variable(r))?)))
            .chain(AZURE_HOST_WORKERS.iter().filter_map(|w| {
                let r = format!("azure-{w}");
                let image = set(&image_variable(&r))?;
                Some((r, image))
            }))
            .collect();
        let start_timeout = set("MCLE_SIDECAR_TIMEOUT")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(60);
        let backend = CliBackend::new(cli, std::process::id().to_string());
        Ok(Some(Containers {
            host: Arc::new(ContainerHost::new(backend, egress, pull_never, kubernetes)),
            aws_images,
            aws_notice: std::sync::Once::new(),
            images,
            start_timeout: Duration::from_secs(start_timeout.clamp(1, 3600)),
        }))
    }

    /// What function containers share with other workloads.
    pub fn host(&self) -> &Arc<ContainerHost> {
        &self.host
    }

    /// The Azure Functions host image the user named for `worker`. Nothing is used by default.
    pub fn azure_host_image(&self, worker: &str) -> Option<&str> {
        self.images
            .get(&format!("azure-{worker}"))
            .map(String::as_str)
    }

    /// How long a container has to start.
    pub fn start_timeout(&self) -> Duration {
        self.start_timeout
    }

    /// The image a zip function of `runtime` runs in, unless there is none or the user turned
    /// AWS's images off.
    pub(crate) fn runtime_image(&self, runtime: &str) -> Option<String> {
        if let Some(image) = self.images.get(runtime) {
            return Some(image.clone());
        }
        let (_, tag) = AWS_IMAGES.iter().find(|(r, _)| *r == runtime)?;
        if !self.aws_images {
            return None;
        }
        self.aws_notice.call_once(|| {
            tracing::warn!(
                "running Lambda functions in AWS's base images (public.ecr.aws/lambda); the \
                 licences of what they contain apply. MCLE_RUNTIME_IMAGES=none turns them off"
            );
        });
        Some(format!("public.ecr.aws/lambda/{tag}"))
    }
}

struct Running {
    id: String,
    ip: IpAddr,
    host: Arc<ContainerHost>,
    /// Removed with the container.
    scratch: Option<PathBuf>,
    logs: Option<tokio::process::Child>,
}

impl Running {
    async fn remove(&mut self) {
        // Not listed means a reset or a stop is already removing it.
        if self.host.take(&self.id) {
            container::remove(self.host.backend().cli(), std::slice::from_ref(&self.id)).await;
        }
        if let Some(mut logs) = self.logs.take() {
            let _ = logs.kill().await;
        }
        if let Some(dir) = self.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

#[async_trait::async_trait]
impl Child for Running {
    async fn wait(&mut self) -> i32 {
        let code = self.host.backend().wait(&self.id).await;
        // Its output is read before it is removed.
        if let Some(mut logs) = self.logs.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), logs.wait()).await;
        }
        self.remove().await;
        code
    }

    async fn kill(&mut self) {
        self.remove().await;
    }
}

pub(crate) struct ContainerLauncher<'a> {
    pub containers: &'a Containers,
    pub runtime: &'a ProcessRuntime,
}

/// A size in Lambda's range, and the CPUs it gets: about one per 1,769 MB, at most two.
fn limits(memory_mb: u32) -> Limits {
    let memory_mb = memory_mb.clamp(128, 10_240);
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u32);
    Limits {
        memory_mb,
        cpus: if memory_mb > 1769 { cores.min(2) } else { 1 },
        pids: 1024,
    }
}

fn failed(e: impl Into<String>) -> FnError {
    FnError::new("Runtime.InvalidRuntime", e)
}

#[async_trait::async_trait]
impl Launcher for ContainerLauncher<'_> {
    fn log_delay(&self) -> Duration {
        Duration::from_millis(150)
    }

    async fn launch(&self, inv: &Invocation) -> Result<Launched, FnError> {
        let c = self.containers;
        let mut env = inv.env.clone();
        let mut mounts = Vec::new();
        let zip = match &inv.image {
            Some(i) => i.clone(),
            None => {
                let dir = self.runtime.code_dir(inv).map_err(|e| {
                    FnError::new(
                        "InvalidZipFileException",
                        format!("Could not unzip uploaded file: {e}"),
                    )
                })?;
                mounts.push(Mount {
                    source: dir,
                    target: "/var/task".into(),
                    read_only: true,
                });
                env.insert("LAMBDA_TASK_ROOT".into(), "/var/task".into());
                env.insert("_HANDLER".into(), inv.handler.clone());
                let reference = c
                    .runtime_image(&inv.runtime)
                    .ok_or_else(|| failed(format!("no image for {}", inv.runtime)))?;
                // The bases for a custom runtime run a `bootstrap` of their own choosing.
                let custom = inv.runtime.starts_with("provided");
                FunctionImage {
                    image: ImageRef {
                        reference,
                        auth: None,
                    },
                    entrypoint: custom
                        .then(|| "/var/task/bootstrap".to_string())
                        .into_iter()
                        .collect(),
                    command: (!custom)
                        .then(|| inv.handler.clone())
                        .into_iter()
                        .filter(|h| !h.is_empty())
                        .collect(),
                    working_dir: None,
                    protocol: ImageProtocol::RuntimeApi,
                }
            }
        };
        let h = &c.host;
        h.pull(&zip.image).await.map_err(failed)?;
        let (network, gateway, proxy) = h.network().await.map_err(failed)?;
        for v in env.values_mut() {
            *v = h.reachable(v, gateway, proxy);
        }

        let mut scratch = None;
        let mut api = None;
        match &zip.protocol {
            ImageProtocol::RuntimeApi => {
                let listener = TcpListener::bind((gateway, 0))
                    .await
                    .map_err(|e| failed(format!("cannot listen on {gateway}: {e}")))?;
                let addr = listener.local_addr().map_err(|e| failed(e.to_string()))?;
                env.insert("AWS_LAMBDA_RUNTIME_API".into(), addr.to_string());
                api = Some(listener);
            }
            ImageProtocol::Fn { .. } => {
                if !cfg!(unix) {
                    return Err(failed("Fn images need Unix sockets"));
                }
                let dir = container::scratch("mcle-fn").map_err(|e| failed(e.to_string()))?;
                let shared = dir.join("iofs");
                open_to_container(&shared).map_err(|e| failed(e.to_string()))?;
                env.insert("FN_LISTENER".into(), "unix:/tmp/iofs/lsnr.sock".to_string());
                env.insert("FN_FORMAT".into(), "http-stream".into());
                mounts.push(Mount {
                    source: shared,
                    target: "/tmp/iofs".into(),
                    read_only: false,
                });
                scratch = Some(dir);
            }
        }
        let spec = ContainerSpec {
            image: zip.image.clone(),
            entrypoint: zip.entrypoint.clone(),
            command: zip.command.clone(),
            env,
            labels: [("mcle.key".to_string(), inv.function.clone())].into(),
            mounts,
            working_dir: zip.working_dir.clone(),
            limits: limits(inv.memory_mb),
            network: Network::Named(network),
            hardened: true,
            ..Default::default()
        };
        let discard = |dir: &Option<PathBuf>| {
            if let Some(d) = dir {
                let _ = std::fs::remove_dir_all(d);
            }
        };
        let id = match h.backend().start_local(&spec).await {
            Ok(id) => id,
            Err(e) => {
                discard(&scratch);
                let hint = if h.pull_never() {
                    " (MCLE_IMAGE_PULL=never: the image must already be present)"
                } else {
                    ""
                };
                return Err(failed(format!("{e}{hint}")));
            }
        };
        h.register(&id, &inv.function);
        let mut running = Running {
            id: id.clone(),
            ip: Ipv4Addr::UNSPECIFIED.into(),
            host: h.clone(),
            scratch: scratch.clone(),
            logs: None,
        };
        // A stop that began while the container was starting did not see it.
        if h.closed() {
            running.remove().await;
            return Err(failed("MCLE is stopping"));
        }
        match h.backend().address(&id).await {
            Ok(ip) => {
                running.ip = ip;
                h.set_address(&id, ip);
            }
            Err(e) => {
                let logs = h.backend().output(&id, 20).await.unwrap_or_default();
                running.remove().await;
                return Err(failed(format!("{e}. {}", logs.trim())));
            }
        }
        let followed = h.backend().follow(&id);
        let mut logs = match followed {
            Ok(logs) => logs,
            Err(e) => {
                running.remove().await;
                return Err(failed(e.to_string()));
            }
        };
        let output = [
            logs.stdout.take().map(|s| Box::new(s) as Output),
            logs.stderr.take().map(|s| Box::new(s) as Output),
        ]
        .into_iter()
        .flatten()
        .collect();
        running.logs = Some(logs);
        let transport = match api {
            Some(api) => Transport::RuntimeApi {
                api,
                peer: Some(running.ip),
            },
            #[cfg(unix)]
            None => Transport::Fn {
                dir: scratch.unwrap_or_default().join("iofs"),
            },
            #[cfg(not(unix))]
            None => return Err(failed("Fn images need Unix sockets")),
        };
        Ok(Launched {
            transport,
            start_timeout: Some(c.start_timeout),
            output,
            child: Box::new(running),
        })
    }
}

/// A directory any user in the container can create a socket in. Its parent is private, so no
/// other user of the machine reaches it.
fn open_to_container(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir(dir)?;
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o777))?;
    Ok(())
}
