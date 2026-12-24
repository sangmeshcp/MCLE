//! Functions in containers (RFC 0009): images, and zip runtimes the host cannot run.
//!
//! Containers join a network of MCLE's own that has no route out. MCLE serves the Runtime API,
//! and forwards to its gateway, on that network's gateway address, so nothing listens beyond
//! the machine.

use crate::container::{self, CliBackend};
use crate::process::{lock, Child, Launched, Launcher, Output, ProcessRuntime, Transport};
use crate::{FnError, FunctionImage, ImageProtocol, Invocation};
use mcle_sdk::traits::{ContainerSpec, ImageRef, Limits, Mount, Network, RegistryAuth};
use mcle_sdk::SandboxId;
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::Command;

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

/// The variable that names the image for a runtime.
pub(crate) fn image_variable(runtime: &str) -> String {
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

struct Net {
    name: String,
    gateway: IpAddr,
    /// The port on the gateway address that reaches MCLE's gateway.
    proxy: Option<u16>,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
struct State {
    /// Running containers: the pool key each was started for, and its address once known.
    live: Mutex<HashMap<String, (String, Option<IpAddr>)>>,
}

impl State {
    fn take(&self, id: &str) -> bool {
        lock(&self.live).remove(id).is_some()
    }

    fn allows(&self, peer: IpAddr) -> bool {
        lock(&self.live).values().any(|(_, ip)| *ip == Some(peer))
    }
}

/// How this instance runs function containers. Present only with `--sidecars`.
pub struct Containers {
    backend: CliBackend,
    egress: bool,
    pull_never: bool,
    aws_images: bool,
    images: BTreeMap<String, String>,
    start_timeout: Duration,
    served: RwLock<Option<(SocketAddr, String)>>,
    net: tokio::sync::Mutex<Option<Net>>,
    state: Arc<State>,
    closed: AtomicBool,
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
            None | Some("none") => false,
            Some("aws") => true,
            Some(v) => return Err(format!("bad MCLE_RUNTIME_IMAGES `{v}` (aws or none)")),
        };
        let images = AWS_IMAGES
            .iter()
            .filter_map(|(r, _)| Some((r.to_string(), set(&image_variable(r))?)))
            .collect();
        let start_timeout = set("MCLE_SIDECAR_TIMEOUT")
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(60);
        Ok(Some(Containers {
            backend: CliBackend::new(cli, std::process::id().to_string()),
            egress,
            pull_never,
            aws_images,
            images,
            start_timeout: Duration::from_secs(start_timeout.clamp(1, 3600)),
            served: RwLock::default(),
            net: Default::default(),
            state: Default::default(),
            closed: AtomicBool::new(false),
        }))
    }

    /// The image a zip function of `runtime` runs in, if the user named or enabled one.
    pub(crate) fn runtime_image(&self, runtime: &str) -> Option<String> {
        if let Some(image) = self.images.get(runtime) {
            return Some(image.clone());
        }
        let (_, tag) = AWS_IMAGES.iter().find(|(r, _)| *r == runtime)?;
        self.aws_images
            .then(|| format!("public.ecr.aws/lambda/{tag}"))
    }

    pub(crate) fn serving(&self, gateway: SocketAddr, public_base_url: &str) {
        let mut gateway = gateway;
        if gateway.ip().is_unspecified() {
            gateway.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        if let Ok(mut s) = self.served.write() {
            *s = Some((gateway, public_base_url.trim_end_matches('/').to_string()));
        }
    }

    pub(crate) async fn reap_orphans(&self) -> Result<(), String> {
        container::reap(self.backend.cli(), self.backend.owner()).await
    }

    /// Removes the containers of a sandbox, or all of them.
    pub(crate) fn forget(&self, sandbox: Option<&SandboxId>) {
        let prefix = sandbox.map(|s| format!("{}|", s.0));
        let ids: Vec<String> = {
            let mut live = lock(&self.state.live);
            let ids: Vec<String> = live
                .iter()
                .filter(|(_, (key, _))| prefix.as_deref().is_none_or(|p| key.starts_with(p)))
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                live.remove(id);
            }
            ids
        };
        if ids.is_empty() {
            return;
        }
        let cli = self.backend.cli().to_path_buf();
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { container::remove(&cli, &ids).await });
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let ids: Vec<String> = lock(&self.state.live).drain().map(|(id, _)| id).collect();
        if !ids.is_empty() {
            container::remove(self.backend.cli(), &ids).await;
        }
        if let Some(net) = self.net.lock().await.take() {
            if let Some(task) = &net.task {
                task.abort();
            }
            let args = ["network", "rm", &net.name].map(String::from);
            if let Err(e) = container::run(self.backend.cli(), &args).await {
                tracing::warn!("removing the function network: {e}");
            }
        }
    }

    fn podman(&self) -> bool {
        self.backend
            .cli()
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("podman"))
    }

    /// The network containers join, created on first use: its name, its gateway address and the
    /// port there that reaches MCLE.
    async fn network(&self) -> Result<(String, IpAddr, Option<u16>), String> {
        let mut slot = self.net.lock().await;
        if let Some(n) = &*slot {
            return Ok((n.name.clone(), n.gateway, n.proxy));
        }
        // A stop takes the network under this lock, after it has set the flag.
        if self.closed.load(Ordering::SeqCst) {
            return Err("MCLE is stopping".into());
        }
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // The time keeps a reused process ID off a network an earlier run left behind.
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let name = format!(
            "{}{}-{started:x}-{}",
            container::NETWORK_PREFIX,
            self.backend.owner(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut args: Vec<String> = vec!["network".into(), "create".into()];
        args.extend(self.backend.labels());
        if !self.egress {
            args.push("--internal".into());
        }
        if !self.podman() {
            // Functions reach MCLE, not each other.
            args.push("--opt=com.docker.network.bridge.enable_icc=false".into());
        }
        args.push(name.clone());
        let cli = self.backend.cli();
        container::run(cli, &args).await?;
        match self.listen(&name).await {
            Ok(net) => {
                let out = (net.name.clone(), net.gateway, net.proxy);
                *slot = Some(net);
                Ok(out)
            }
            Err(e) => {
                let _ = container::run(cli, &["network", "rm", &name].map(String::from)).await;
                Err(e)
            }
        }
    }

    async fn listen(&self, name: &str) -> Result<Net, String> {
        let template = if self.podman() {
            "{{range .Subnets}}{{.Gateway}} {{end}}"
        } else {
            "{{range .IPAM.Config}}{{.Gateway}} {{end}}"
        };
        let args = ["network", "inspect", "-f", template, name].map(String::from);
        let out = container::run(self.backend.cli(), &args).await?;
        let gateway = out
            .split_whitespace()
            .find_map(|a| a.parse::<IpAddr>().ok())
            .filter(|a| !a.is_unspecified())
            .ok_or(
                "the container network has no gateway address, so containers on it cannot \
                 reach MCLE; MCLE_CONTAINER_EGRESS=1 gives a network that has one",
            )?;
        let served = self.served.read().ok().and_then(|s| s.clone());
        let unreachable = |e: std::io::Error| {
            format!(
                "cannot listen on the container network's gateway {gateway}: {e}. The CLI's \
                 containers must run on this machine's own network (rootful Docker or Podman \
                 on Linux)"
            )
        };
        let listener = TcpListener::bind((gateway, 0)).await.map_err(unreachable)?;
        let (proxy, task) = match served {
            Some((to, _)) => {
                let port = listener.local_addr().map_err(unreachable)?.port();
                let state = self.state.clone();
                let task = tokio::spawn(forward(listener, to, state));
                (Some(port), Some(task))
            }
            None => (None, None),
        };
        Ok(Net {
            name: name.to_string(),
            gateway,
            proxy,
            task,
        })
    }

    /// Points values that name MCLE's gateway at the address containers reach it by.
    fn reachable(&self, value: &str, gateway: IpAddr, proxy: Option<u16>) -> String {
        let served = self.served.read().ok().and_then(|s| s.clone());
        let (Some((to, public)), Some(port)) = (served, proxy) else {
            return value.to_string();
        };
        let inside = SocketAddr::new(gateway, port).to_string();
        let local = ["localhost", "127.0.0.1", "[::1]"]
            .iter()
            .flat_map(|h| ["http", "https"].map(|s| format!("{s}://{h}:{}", to.port())));
        for base in local.chain([public]) {
            let Some(rest) = value.strip_prefix(base.as_str()) else {
                continue;
            };
            if rest.is_empty() || rest.starts_with('/') {
                let scheme = base.split("://").next().unwrap_or("http");
                return format!("{scheme}://{inside}{rest}");
            }
        }
        value.to_string()
    }

    /// Makes sure the daemon has the image, without any credential of the machine's user.
    async fn pull(&self, image: &ImageRef) -> Result<(), String> {
        let reference = &image.reference;
        if !container::valid_image(reference) {
            return Err(format!("`{reference}` is not an image reference"));
        }
        let cli = self.backend.cli();
        // Images in MCLE's own registry are pulled every time, as a tag may have moved.
        if image.auth.is_none() {
            let args = ["image", "inspect", "-f", "{{.Id}}", reference].map(String::from);
            if self.pull_never || container::run(cli, &args).await.is_ok() {
                return Ok(());
            }
        }
        let dir = container::scratch("mcle-pull").map_err(|e| e.to_string())?;
        let pulled = async {
            let config = pull_config(&dir, image.auth.as_ref(), reference)?;
            let mut args = vec!["pull".to_string()];
            if self.podman() && image.auth.is_some() {
                args.push("--tls-verify=false".into());
            }
            args.push(reference.clone());
            let env = [
                ("DOCKER_CONFIG", dir.as_path()),
                ("REGISTRY_AUTH_FILE", config.as_path()),
            ];
            container::run_env(cli, &args, &env).await
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        pulled.map(|_| ())
    }
}

/// A CLI configuration holding only the credentials of this pull. Where the user's Docker
/// points at another daemon, that choice is kept.
fn pull_config(
    dir: &Path,
    auth: Option<&RegistryAuth>,
    reference: &str,
) -> Result<PathBuf, String> {
    use base64::Engine as _;
    let mut config = serde_json::Map::new();
    let mut auths = serde_json::Map::new();
    if let (Some(a), Some((registry, _))) = (auth, reference.split_once('/')) {
        let pair = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", a.username, a.password));
        auths.insert(registry.to_string(), serde_json::json!({"auth": pair}));
    }
    config.insert("auths".into(), auths.into());
    let own = std::env::var_os("DOCKER_CONFIG")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".docker")));
    if let Some(own) = own {
        let current = std::fs::read(own.join("config.json"))
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| v.get("currentContext").cloned());
        if let Some(current) = current {
            config.insert("currentContext".into(), current);
            #[cfg(unix)]
            std::os::unix::fs::symlink(own.join("contexts"), dir.join("contexts"))
                .map_err(|e| e.to_string())?;
        }
    }
    let path = dir.join("config.json");
    let body = serde_json::Value::Object(config).to_string();
    container::write_private(&path, body.as_bytes()).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Carries connections from containers to the gateway. Connections from anything else are
/// dropped; a container may connect just before its address is known.
async fn forward(listener: TcpListener, to: SocketAddr, state: Arc<State>) {
    while let Ok((mut from, peer)) = listener.accept().await {
        let state = state.clone();
        tokio::spawn(async move {
            for _ in 0..100 {
                if state.allows(peer.ip()) {
                    if let Ok(mut gateway) = TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut from, &mut gateway).await;
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
    }
}

struct Running {
    id: String,
    ip: IpAddr,
    backend: CliBackend,
    state: Arc<State>,
    /// Removed with the container.
    scratch: Option<PathBuf>,
    logs: Option<tokio::process::Child>,
}

impl Running {
    async fn remove(&mut self) {
        // Not listed means a reset or a stop is already removing it.
        if self.state.take(&self.id) {
            container::remove(self.backend.cli(), std::slice::from_ref(&self.id)).await;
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
        let args = ["wait".to_string(), self.id.clone()];
        let code = Command::new(self.backend.cli())
            .args(&args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .unwrap_or(-1);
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
        c.pull(&zip.image).await.map_err(failed)?;
        let (network, gateway, proxy) = c.network().await.map_err(failed)?;
        for v in env.values_mut() {
            *v = c.reachable(v, gateway, proxy);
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
        let id = match c.backend.start_local(&spec).await {
            Ok(id) => id,
            Err(e) => {
                discard(&scratch);
                let hint = if c.pull_never {
                    " (MCLE_IMAGE_PULL=never: the image must already be present)"
                } else {
                    ""
                };
                return Err(failed(format!("{e}{hint}")));
            }
        };
        lock(&c.state.live).insert(id.clone(), (inv.function.clone(), None));
        let mut running = Running {
            id: id.clone(),
            ip: Ipv4Addr::UNSPECIFIED.into(),
            backend: c.backend.clone(),
            state: c.state.clone(),
            scratch: scratch.clone(),
            logs: None,
        };
        // A stop that began while the container was starting did not see it.
        if c.closed.load(Ordering::SeqCst) {
            running.remove().await;
            return Err(failed("MCLE is stopping"));
        }
        match c.backend.address(&id).await {
            Ok(ip) => {
                running.ip = ip;
                if let Some(entry) = lock(&c.state.live).get_mut(&id) {
                    entry.1 = Some(ip);
                }
            }
            Err(e) => {
                let logs = c.backend.output(&id, 20).await.unwrap_or_default();
                running.remove().await;
                return Err(failed(format!("{e}. {}", logs.trim())));
            }
        }
        let followed = Command::new(c.backend.cli())
            .args(["logs", "-f", &id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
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
