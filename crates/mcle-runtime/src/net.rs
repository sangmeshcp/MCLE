//! What every container MCLE runs shares (RFC 0009): a network of MCLE's own with no route
//! out, the forwarding that lets those containers reach the gateway on it, image pulls without
//! the machine's credentials, and the list of live containers.

use crate::container::{self, CliBackend};
use crate::process::lock;
use mcle_sdk::traits::{ImageRef, RegistryAuth};
use mcle_sdk::SandboxId;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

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

    pub(crate) fn allows(&self, peer: IpAddr) -> bool {
        lock(&self.live).values().any(|(_, ip)| *ip == Some(peer))
    }
}

/// The containers of one instance. Present only with `--sidecars`.
pub struct ContainerHost {
    backend: CliBackend,
    egress: bool,
    pull_never: bool,
    kubernetes: bool,
    served: RwLock<Option<(SocketAddr, String)>>,
    net: tokio::sync::Mutex<Option<Net>>,
    state: Arc<State>,
    closed: AtomicBool,
    starting: AtomicUsize,
    removing: Arc<AtomicUsize>,
}

/// Held while containers are being started, so that a stop waits to remove them.
pub struct Starting<'a>(&'a ContainerHost);

impl Drop for Starting<'_> {
    fn drop(&mut self) {
        self.0.starting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Held while containers that are off the list are being removed. Taken before they leave it,
/// so that a stop sees them in one place or the other.
struct Removing(Arc<AtomicUsize>);

impl Removing {
    fn new(count: &Arc<AtomicUsize>) -> Removing {
        count.fetch_add(1, Ordering::SeqCst);
        Removing(count.clone())
    }
}

impl Drop for Removing {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Bounded: a daemon that hangs must not keep MCLE from stopping.
async fn until_none(count: &AtomicUsize, most: Duration) {
    let end = tokio::time::Instant::now() + most;
    while count.load(Ordering::SeqCst) != 0 && tokio::time::Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

impl ContainerHost {
    pub(crate) fn new(
        backend: CliBackend,
        egress: bool,
        pull_never: bool,
        kubernetes: bool,
    ) -> Self {
        ContainerHost {
            kubernetes,
            backend,
            egress,
            pull_never,
            served: RwLock::default(),
            net: Default::default(),
            state: Default::default(),
            closed: AtomicBool::new(false),
            starting: Default::default(),
            removing: Default::default(),
        }
    }

    pub fn backend(&self) -> &CliBackend {
        &self.backend
    }

    pub fn pull_never(&self) -> bool {
        self.pull_never
    }

    /// Whether `--kubernetes` allows the privileged cluster containers.
    pub fn kubernetes(&self) -> bool {
        self.kubernetes
    }

    /// Where the gateway serves, once it does.
    pub fn gateway(&self) -> Option<SocketAddr> {
        let served = self.served.read().ok()?;
        served.as_ref().map(|(to, _)| *to)
    }

    /// Whether MCLE is stopping, after which nothing may be started.
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Call before creating the network or a container, then check [`ContainerHost::closed`].
    pub fn starting(&self) -> Starting<'_> {
        self.starting.fetch_add(1, Ordering::SeqCst);
        Starting(self)
    }

    /// Records a running container, so that a stop or a reset removes it. `key` begins with
    /// whatever its owner's [`ContainerHost::forget`] calls name.
    pub fn register(&self, id: &str, key: &str) {
        lock(&self.state.live).insert(id.to_string(), (key.to_string(), None));
    }

    /// Lets the container at `ip` use the forwarded gateway and the Runtime API.
    pub fn set_address(&self, id: &str, ip: IpAddr) {
        if let Some(entry) = lock(&self.state.live).get_mut(id) {
            entry.1 = Some(ip);
        }
    }

    /// Whether a registered container is still listed: a reset or a stop takes it off.
    pub fn holds(&self, id: &str) -> bool {
        lock(&self.state.live).contains_key(id)
    }

    /// Removes those of the containers that no reset or stop is removing already.
    pub async fn remove(&self, ids: &[String]) {
        let _removing = Removing::new(&self.removing);
        let mut ids = ids.to_vec();
        ids.retain(|id| self.state.take(id));
        if !ids.is_empty() {
            container::remove(self.backend.cli(), &ids).await;
        }
    }

    pub fn serving(&self, gateway: SocketAddr, public_base_url: &str) {
        let mut gateway = gateway;
        if gateway.ip().is_unspecified() {
            gateway.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        if let Ok(mut s) = self.served.write() {
            *s = Some((gateway, public_base_url.trim_end_matches('/').to_string()));
        }
    }

    pub async fn reap_orphans(&self) -> Result<(), String> {
        container::reap(self.backend.cli(), self.backend.owner()).await
    }

    /// Removes the containers of a sandbox, or all of them.
    pub fn forget(&self, sandbox: Option<&SandboxId>) {
        let prefix = sandbox.map(|s| format!("{}|", s.0));
        let removing = Removing::new(&self.removing);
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
            rt.spawn(async move {
                container::remove(&cli, &ids).await;
                drop(removing);
            });
        }
    }

    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::SeqCst);
        until_none(&self.starting, Duration::from_secs(3)).await;
        let ids: Vec<String> = lock(&self.state.live).drain().map(|(id, _)| id).collect();
        if !ids.is_empty() {
            container::remove(self.backend.cli(), &ids).await;
        }
        until_none(&self.removing, Duration::from_secs(10)).await;
        if let Some(net) = self.net.lock().await.take() {
            if let Some(task) = &net.task {
                task.abort();
            }
            let args = ["network", "rm", &net.name].map(String::from);
            if let Err(e) = container::run(self.backend.cli(), &args).await {
                tracing::warn!("removing the container network: {e}");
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
    pub async fn network(&self) -> Result<(String, IpAddr, Option<u16>), String> {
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
    pub fn reachable(&self, value: &str, gateway: IpAddr, proxy: Option<u16>) -> String {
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
    pub async fn pull(&self, image: &ImageRef) -> Result<(), String> {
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
