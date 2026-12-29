//! Kubernetes clusters (RFC 0009): one privileged k3s container each, only with `--kubernetes`.
//!
//! Nothing a request sent reaches the container's image, options or arguments. MCLE connects to
//! the API server over the container network and forwards a loopback port to it, so the network
//! keeps having no route out. Bearer tokens are judged by the cluster's [`ClusterOwner`], which
//! the API server asks through a webhook only its own container can reach.

use crate::{invalid, key_of, lock, Compute, Key, Shared};
use mcle_runtime::{container, ContainerHost};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::traits::{ContainerSpec, ImageRef, Limits, Mount, Network};
use mcle_sdk::{CloudError, SandboxId};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// The only image that is ever run privileged (decision 0066).
pub const IMAGE: &str = "rancher/k3s:v1.37.4-k3s1";
/// The most clusters MCLE runs at once.
pub const MAX_CLUSTERS: usize = 8;
const MARKER: &str = "cluster-live";
const API_PORT: u16 = 6443;
const READY_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_REVIEW: usize = 64 * 1024;

/// A default route is needed by k3s, which a network with no way out does not give; `$1` is that
/// network's gateway, so nothing leaves through it.
const SCRIPT: &str = r#"ip route add default via "$1" 2>/dev/null
exec /bin/k3s server --disable=traefik --disable=servicelb --disable=metrics-server \
 --disable=local-storage --tls-san=127.0.0.1 \
 --kube-apiserver-arg=authentication-token-webhook-config-file=/etc/mcle/webhook.yaml \
 --kube-apiserver-arg=authentication-token-webhook-version=v1 \
 --kube-apiserver-arg=authentication-token-webhook-cache-ttl=10s \
 --kube-apiserver-arg=admission-control-config-file=/etc/mcle/admission.yaml"#;

/// A guard rail against privileged pods; a cluster administrator can lift it per namespace.
const ADMISSION: &str = "apiVersion: apiserver.config.k8s.io/v1
kind: AdmissionConfiguration
plugins:
- name: PodSecurity
  configuration:
    apiVersion: pod-security.admission.config.k8s.io/v1
    kind: PodSecurityConfiguration
    defaults:
      enforce: baseline
      enforce-version: latest
";

/// The labels a cluster's node should carry, read again while the cluster runs.
pub type NodeLabels = dyn Fn() -> BTreeMap<String, String> + Send + Sync;

/// What the engine asks of the facade that owns a cluster.
#[async_trait::async_trait]
pub trait ClusterOwner: Send + Sync + 'static {
    /// False once the cluster's record is gone, when its container goes too.
    fn exists(&self) -> bool;

    /// The user name of a bearer token's caller, if the cloud lets them use this cluster.
    async fn authenticate(&self, gateway: Gateway, token: &str) -> Option<String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClusterPhase {
    Creating,
    Ready,
    Failed(String),
}

/// `None` where MCLE runs nothing for a cluster, which then behaves as without `--kubernetes`.
#[derive(Clone, Debug)]
pub struct ClusterStatus {
    pub phase: ClusterPhase,
    /// `127.0.0.1:port` once ready, else empty.
    pub endpoint: String,
    /// The certificate authority, as base64 of its PEM, once ready.
    pub ca: String,
}

/// The administrator's client certificate, each part as base64 of its PEM. Never logged.
#[derive(Clone)]
pub struct Credentials {
    pub server: String,
    pub ca: String,
    pub certificate: String,
    pub key: String,
}

impl Credentials {
    /// The `user` of a kubeconfig that authenticates with the administrator certificate.
    pub fn certificate_user(&self) -> Value {
        json!({"client-certificate-data": self.certificate, "client-key-data": self.key})
    }

    /// A kubeconfig, written as JSON, which every YAML reader takes.
    pub fn kubeconfig(&self, cluster: &str, user: &str, auth: Value) -> String {
        json!({
            "apiVersion": "v1",
            "kind": "Config",
            "preferences": {},
            "clusters": [{"name": cluster, "cluster": {
                "server": self.server, "certificate-authority-data": self.ca}}],
            "users": [{"name": user, "user": auth}],
            "contexts": [{"name": cluster, "context": {"cluster": cluster, "user": user}}],
            "current-context": cluster,
        })
        .to_string()
    }
}

/// The emulator's own API, for a [`ClusterOwner`] to judge a token with: the request passes
/// authentication, IAM and everything else as any client's does.
#[derive(Clone, Copy, Debug)]
pub struct Gateway(SocketAddr);

impl Gateway {
    /// The status of a request, or `None` when it could not be made.
    pub async fn status(
        &self,
        method: &str,
        host: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Option<u16> {
        // A value taken from a token must not add lines to the request.
        let clean = |s: &str| !s.chars().any(|c| c.is_control());
        let ok = [method, host, path].iter().all(|s| clean(s))
            && !path.contains(' ')
            && headers.iter().all(|(k, v)| clean(k) && clean(v));
        if !ok {
            return None;
        }
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        head.push_str(body);
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut stream = TcpStream::connect(self.0).await.ok()?;
            stream.write_all(head.as_bytes()).await.ok()?;
            let mut start = [0u8; 12];
            stream.read_exact(&mut start).await.ok()?;
            std::str::from_utf8(start.get(9..)?).ok()?.parse().ok()
        })
        .await
        .ok()
        .flatten()
    }
}

pub(crate) struct Cluster {
    generation: u64,
    phase: ClusterPhase,
    credentials: Option<Credentials>,
    /// The container, once it runs.
    container: Option<String>,
    labels: Option<Arc<NodeLabels>>,
    cancel: watch::Sender<bool>,
}

fn marked(s: &Shared, k: &Key, generation: u64) -> bool {
    s.state
        .get(MARKER, &SandboxId(k.0.clone()), &k.1)
        .is_some_and(|m| m["owner"] == s.nonce.as_str() && m["generation"] == generation)
}

impl Compute {
    /// Whether clusters run: only with `--sidecars` and `--kubernetes`.
    pub fn kubernetes(&self) -> bool {
        let host = self.shared.containers.as_ref();
        host.is_some_and(|h| h.kubernetes())
    }

    /// Keeps the node of the cluster `key` labelled as `labels` answers. Labels that are not
    /// valid Kubernetes labels are left out.
    pub fn label_nodes(&self, sb: &SandboxId, key: &str, labels: Arc<NodeLabels>) {
        if let Some(c) = lock(&self.shared.clusters).get_mut(&key_of(sb, key)) {
            c.labels = Some(labels);
        }
    }

    /// The clusters that stored state wants, with the data each was created with, for a facade
    /// to create again after the state was replaced. `prefix` begins the facade's keys.
    pub fn desired_clusters(&self, sb: &SandboxId, prefix: &str) -> Vec<(String, Value)> {
        let found = self.shared.state.list(MARKER, sb, prefix);
        found
            .into_iter()
            .map(|(key, m)| (key, m["data"].clone()))
            .collect()
    }
}

pub(crate) fn create(
    s: &Arc<Shared>,
    sb: &SandboxId,
    key: &str,
    data: Value,
    owner: Arc<dyn ClusterOwner>,
) {
    let Some(host) = s.containers.clone().filter(|h| h.kubernetes()) else {
        return;
    };
    let k = key_of(sb, key);
    let mut clusters = lock(&s.clusters);
    if let Some(c) = clusters.get(&k) {
        // A reset may have removed the container of a cluster that imported state still names.
        let removed = c.container.as_ref().is_some_and(|id| !host.holds(id));
        if marked(s, &k, c.generation) && !removed {
            return;
        }
        c.cancel.send_replace(true);
    }
    let running = clusters
        .iter()
        .filter(|(other, c)| **other != k && !matches!(c.phase, ClusterPhase::Failed(_)))
        .count();
    let generation = s.generation.fetch_add(1, Ordering::SeqCst) + 1;
    s.state.put(
        MARKER,
        sb,
        key,
        json!({"owner": s.nonce, "generation": generation, "data": data}),
    );
    let phase = if running >= MAX_CLUSTERS {
        ClusterPhase::Failed(format!("MCLE runs at most {MAX_CLUSTERS} clusters at once"))
    } else {
        ClusterPhase::Creating
    };
    let start = phase == ClusterPhase::Creating;
    let (cancel, cancelled) = watch::channel(false);
    clusters.insert(
        k.clone(),
        Cluster {
            generation,
            phase,
            credentials: None,
            container: None,
            labels: None,
            cancel,
        },
    );
    drop(clusters);
    if start {
        let watch = Watch {
            shared: s.clone(),
            host,
            key: k,
            generation,
            owner,
            cancelled,
        };
        tokio::spawn(run(watch));
    }
}

pub(crate) fn status(s: &Shared, sb: &SandboxId, key: &str) -> Option<ClusterStatus> {
    let k = key_of(sb, key);
    s.containers.as_ref().filter(|h| h.kubernetes())?;
    s.state.get(MARKER, sb, key)?;
    let clusters = lock(&s.clusters);
    let c = clusters.get(&k).filter(|c| marked(s, &k, c.generation));
    let creds = c.and_then(|c| c.credentials.as_ref());
    Some(ClusterStatus {
        // Restored state names a cluster before its facade has started it again.
        phase: c.map_or(ClusterPhase::Creating, |c| c.phase.clone()),
        endpoint: creds
            .and_then(|c| c.server.strip_prefix("https://"))
            .unwrap_or_default()
            .to_string(),
        ca: creds.map(|c| c.ca.clone()).unwrap_or_default(),
    })
}

pub(crate) fn credentials(
    s: &Shared,
    sb: &SandboxId,
    key: &str,
) -> Result<Credentials, CloudError> {
    let k = key_of(sb, key);
    let clusters = lock(&s.clusters);
    let c = clusters.get(&k).filter(|c| marked(s, &k, c.generation));
    match c.map(|c| (&c.phase, &c.credentials)) {
        Some((ClusterPhase::Ready, Some(creds))) => Ok(creds.clone()),
        Some((ClusterPhase::Failed(why), _)) => Err(CloudError::new(
            ErrorKind::Conflict,
            format!("The cluster failed: {why}"),
        )),
        _ => Err(CloudError::new(
            ErrorKind::Conflict,
            "The cluster is not ready yet",
        )),
    }
}

pub(crate) fn delete(s: &Shared, sb: &SandboxId, key: &str) {
    s.state.delete(MARKER, sb, key);
    if let Some(c) = lock(&s.clusters).remove(&key_of(sb, key)) {
        c.cancel.send_replace(true);
    }
}

struct Watch {
    shared: Arc<Shared>,
    host: Arc<ContainerHost>,
    key: Key,
    generation: u64,
    owner: Arc<dyn ClusterOwner>,
    cancelled: watch::Receiver<bool>,
}

/// What a cluster holds outside this process's memory.
#[derive(Default)]
struct Resources {
    container: Option<String>,
    scratch: Option<PathBuf>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Watch {
    /// Whether the cluster is no longer wanted.
    fn gone(&self) -> bool {
        *self.cancelled.borrow()
            || self.host.closed()
            || !marked(&self.shared, &self.key, self.generation)
            || !self.owner.exists()
    }

    fn set(&self, phase: ClusterPhase, credentials: Option<Credentials>) {
        if let Some(c) = lock(&self.shared.clusters)
            .get_mut(&self.key)
            .filter(|c| c.generation == self.generation)
        {
            c.phase = phase;
            c.credentials = credentials;
        }
    }

    /// Drops the entry of a cluster nothing wants any more, before its container is removed, so
    /// that state imported meanwhile starts it again. False when it is wanted after all.
    fn forget(&self, container: Option<&str>) -> bool {
        if *self.cancelled.borrow() || self.host.closed() {
            return true;
        }
        let mut clusters = lock(&self.shared.clusters);
        let gone = self.gone();
        if !gone && container.is_none_or(|id| self.host.holds(id)) {
            return false;
        }
        if clusters
            .get(&self.key)
            .is_some_and(|c| c.generation == self.generation)
        {
            clusters.remove(&self.key);
            // The record went by another route than delete, such as its resource group.
            if gone && marked(&self.shared, &self.key, self.generation) {
                let sb = SandboxId(self.key.0.clone());
                self.shared.state.delete(MARKER, &sb, &self.key.1);
            }
        }
        true
    }

    /// Brings the node's labels in line with what the facade answers, if they changed.
    async fn label(&self, id: &str, applied: &mut BTreeMap<String, String>) {
        let source = {
            let clusters = lock(&self.shared.clusters);
            let c = clusters
                .get(&self.key)
                .filter(|c| c.generation == self.generation && c.phase == ClusterPhase::Ready);
            c.and_then(|c| c.labels.clone())
        };
        let Some(mut wanted) = source.map(|f| f()) else {
            return;
        };
        wanted.retain(|k, v| valid_label(k, v));
        if wanted == *applied {
            return;
        }
        use mcle_sdk::traits::ExecutionBackend as _;
        let backend = self.host.backend();
        match backend.exec(id, &label_command(applied, &wanted)).await {
            // The node registers a moment after the API server answers.
            Ok(out) if out.trim().is_empty() => {}
            Ok(_) => *applied = wanted,
            Err(e) => tracing::warn!("cannot label a cluster's node: {e}"),
        }
    }

    fn set_container(&self, id: &str) {
        if let Some(c) = lock(&self.shared.clusters)
            .get_mut(&self.key)
            .filter(|c| c.generation == self.generation)
        {
            c.container = Some(id.to_string());
        }
    }

    async fn release(&self, r: &mut Resources) {
        for task in r.tasks.drain(..) {
            task.abort();
        }
        if let Some(id) = r.container.take() {
            if self.host.take(&id) {
                container::remove(self.host.backend().cli(), &[id]).await;
            }
        }
        if let Some(dir) = r.scratch.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// The reason a container that stopped gives, without what could be a secret.
    async fn exit_reason(&self, id: &str) -> String {
        let logs = self.host.backend().output(id, 20).await.unwrap_or_default();
        let kept: Vec<&str> = logs
            .lines()
            .filter(|l| !l.contains("-----BEGIN") && !l.contains("token"))
            .collect();
        let tail: String = kept
            .iter()
            .rev()
            .take(5)
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .join("\n");
        let tail: String = tail.chars().take(2000).collect();
        format!("k3s stopped: {tail}")
    }
}

async fn run(mut w: Watch) {
    let mut r = Resources::default();
    match bring_up(&mut w, &mut r).await {
        Ok(Some(credentials)) => w.set(ClusterPhase::Ready, Some(credentials)),
        Ok(None) => {}
        Err(why) => {
            tracing::warn!("a Kubernetes cluster failed to start: {why}");
            w.set(ClusterPhase::Failed(why), None);
            w.release(&mut r).await;
        }
    }
    let mut ticks = 0u32;
    let mut applied = BTreeMap::new();
    loop {
        while !w.gone() && r.container.as_ref().is_none_or(|id| w.host.holds(id)) {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(250)) => {}
                _ = w.cancelled.wait_for(|c| *c) => break,
            }
            ticks = ticks.wrapping_add(1);
            if let Some(id) = r.container.clone().filter(|_| ticks.is_multiple_of(8)) {
                if w.host.backend().inspect_running(&id).await == Some(false) {
                    let why = w.exit_reason(&id).await;
                    w.set(ClusterPhase::Failed(why), None);
                    w.release(&mut r).await;
                } else {
                    w.label(&id, &mut applied).await;
                }
            }
        }
        if w.forget(r.container.as_deref()) {
            break;
        }
    }
    w.release(&mut r).await;
}

/// Kubernetes label syntax; it also keeps a value from reading as an option.
fn valid_label(key: &str, value: &str) -> bool {
    let part = |s: &str| {
        s.len() <= 63
            && s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.ends_with(|c: char| c.is_ascii_alphanumeric())
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    let name = match key.split_once('/') {
        Some((prefix, name)) => {
            let dns = prefix.len() <= 253 && prefix.split('.').all(part);
            dns.then_some(name)
        }
        None => Some(key),
    };
    name.is_some_and(part) && (value.is_empty() || part(value))
}

fn label_command(old: &BTreeMap<String, String>, new: &BTreeMap<String, String>) -> Vec<String> {
    let mut command: Vec<String> = ["kubectl", "label", "node", "--all", "--overwrite"]
        .map(String::from)
        .into();
    command.extend(new.iter().map(|(k, v)| format!("{k}={v}")));
    let removed = old.keys().filter(|k| !new.contains_key(*k));
    command.extend(removed.map(|k| format!("{k}-")));
    command
}

/// `Ok(None)` when the cluster stopped being wanted while it started.
async fn bring_up(w: &mut Watch, r: &mut Resources) -> Result<Option<Credentials>, String> {
    let host = w.host.clone();
    host.pull(&ImageRef {
        reference: IMAGE.into(),
        auth: None,
    })
    .await
    .map_err(|e| format!("cannot pull {IMAGE}: {e}"))?;
    // State restored at start applies before the gateway listens.
    let deadline = Instant::now() + Duration::from_secs(60);
    let served = loop {
        if w.gone() {
            return Ok(None);
        }
        if let Some(at) = host.gateway() {
            break at;
        }
        if Instant::now() > deadline {
            return Err("MCLE's gateway is not serving".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let starting = host.starting();
    if w.gone() {
        return Ok(None);
    }
    let (network, gateway, _) = host.network().await?;

    let (address, addresses) = watch::channel(None::<IpAddr>);
    let listener = TcpListener::bind((gateway, 0))
        .await
        .map_err(|e| format!("cannot listen on {gateway}: {e}"))?;
    let at = listener.local_addr().map_err(|e| e.to_string())?;
    let path = format!("/tokenreview/{}", w.shared.ids.uuid().simple());
    let dir = container::scratch("mcle-k8s").map_err(|e| e.to_string())?;
    r.scratch = Some(dir.clone());
    let webhook = format!(
        "apiVersion: v1\nkind: Config\nclusters:\n- name: mcle\n  cluster:\n    server: \
         http://{at}{path}\nusers:\n- name: apiserver\n  user: {{}}\ncontexts:\n- name: webhook\n  \
         context:\n    cluster: mcle\n    user: apiserver\ncurrent-context: webhook\n"
    );
    for (name, content) in [
        ("webhook.yaml", webhook.as_str()),
        ("admission.yaml", ADMISSION),
    ] {
        container::write_private(&dir.join(name), content.as_bytes()).map_err(|e| e.to_string())?;
    }
    r.tasks.push(tokio::spawn(serve_reviews(
        listener,
        path,
        addresses,
        Gateway(served),
        w.owner.clone(),
    )));

    let spec = ContainerSpec {
        image: ImageRef {
            reference: IMAGE.into(),
            auth: None,
        },
        entrypoint: vec![
            "/bin/sh".into(),
            "-c".into(),
            SCRIPT.into(),
            "mcle-k3s".into(),
            gateway.to_string(),
        ],
        network: Network::Named(network),
        mounts: vec![Mount {
            source: dir,
            target: "/etc/mcle".into(),
            read_only: true,
        }],
        limits: Limits {
            memory_mb: 4096,
            ..Default::default()
        },
        ..Default::default()
    };
    // The one place that asks for a privileged container, with nothing from a request.
    let options = ["--privileged", "--tmpfs=/run", "--tmpfs=/var/run"].map(String::from);
    let id = host
        .backend()
        .start_local_with(&spec, &options)
        .await
        .map_err(|e| format!("cannot start k3s: {e}"))?;
    host.register(&id, &format!("{}|cluster|{}", w.key.0, w.key.1));
    r.container = Some(id.clone());
    w.set_container(&id);
    drop(starting);

    let backend = host.backend();
    let ip = match backend.address(&id).await {
        Ok(ip) => ip,
        Err(_) => return Err(w.exit_reason(&id).await),
    };
    address.send_replace(Some(ip));
    let forwarded = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|e| format!("cannot listen on the loopback address: {e}"))?;
    let port = forwarded.local_addr().map_err(|e| e.to_string())?.port();
    r.tasks.push(tokio::spawn(forward(
        forwarded,
        SocketAddr::new(ip, API_PORT),
    )));

    let ready = ["kubectl", "get", "--raw=/readyz"].map(String::from);
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if w.gone() || !host.holds(&id) {
            return Ok(None);
        }
        if backend.inspect_running(&id).await == Some(false) {
            return Err(w.exit_reason(&id).await);
        }
        use mcle_sdk::traits::ExecutionBackend as _;
        let answer = backend.exec(&id, &ready).await;
        if answer.as_ref().is_ok_and(|a| a.trim() == "ok") {
            break;
        }
        if Instant::now() > deadline {
            let last = answer.err().unwrap_or_default();
            return Err(format!(
                "k3s did not become ready in {} seconds: {last}",
                READY_TIMEOUT.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    use mcle_sdk::traits::ExecutionBackend as _;
    let file = ["cat", "/etc/rancher/k3s/k3s.yaml"].map(String::from);
    let config = backend
        .exec(&id, &file)
        .await
        .map_err(|e| format!("cannot read the cluster's credentials: {e}"))?;
    parse_credentials(&config, port)
        .ok_or_else(|| "k3s wrote no usable credentials".to_string())
        .map(Some)
}

fn parse_credentials(config: &str, port: u16) -> Option<Credentials> {
    let field = |name: &str| {
        config
            .lines()
            .find_map(|l| l.trim().strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
            .filter(|v| {
                !v.is_empty()
                    && v.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"+/=".contains(&c))
            })
            .map(String::from)
    };
    Some(Credentials {
        server: format!("https://127.0.0.1:{port}"),
        ca: field("certificate-authority-data")?,
        certificate: field("client-certificate-data")?,
        key: field("client-key-data")?,
    })
}

/// Carries loopback connections to the API server; TLS runs end to end.
async fn forward(listener: TcpListener, to: SocketAddr) {
    let mut open = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((mut from, _)) = accepted else { return };
                open.spawn(async move {
                    if let Ok(mut server) = TcpStream::connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut from, &mut server).await;
                    }
                });
            }
            Some(_) = open.join_next() => {}
        }
    }
}

/// Answers the API server's token reviews, from its own container's address only.
async fn serve_reviews(
    listener: TcpListener,
    path: String,
    address: watch::Receiver<Option<IpAddr>>,
    gateway: Gateway,
    owner: Arc<dyn ClusterOwner>,
) {
    while let Ok((stream, peer)) = listener.accept().await {
        let (path, mut address, owner) = (path.clone(), address.clone(), owner.clone());
        tokio::spawn(async move {
            let allowed = tokio::time::timeout(Duration::from_secs(10), async {
                address
                    .wait_for(Option::is_some)
                    .await
                    .is_ok_and(|a| *a == Some(peer.ip()))
            })
            .await
            .unwrap_or_default();
            if allowed {
                let limit = Duration::from_secs(30);
                let _ = tokio::time::timeout(limit, review(stream, &path, gateway, owner)).await;
            }
        });
    }
}

async fn review(
    mut stream: TcpStream,
    path: &str,
    gateway: Gateway,
    owner: Arc<dyn ClusterOwner>,
) -> Result<(), CloudError> {
    let io = |e: std::io::Error| invalid(e.to_string());
    let mut got = Vec::new();
    let mut chunk = [0u8; 4096];
    let body = loop {
        let n = stream.read(&mut chunk).await.map_err(io)?;
        if n == 0 || got.len() + n > MAX_REVIEW {
            return Ok(());
        }
        got.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(got.get(..end).unwrap_or_default()).to_string();
        let line = head.lines().next().unwrap_or_default();
        // The API server appends a query (`?timeout=30s`) to the address it was given.
        let target = line.strip_prefix("POST ").and_then(|r| r.split(' ').next());
        if target.map(|t| t.split('?').next().unwrap_or_default()) != Some(path) {
            return Ok(());
        }
        let length: usize = head
            .lines()
            .filter_map(|l| l.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse().ok())
            .unwrap_or(0);
        if length > MAX_REVIEW {
            return Ok(());
        }
        if got.len() >= end + 4 + length {
            break got
                .get(end + 4..end + 4 + length)
                .unwrap_or_default()
                .to_vec();
        }
    };
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    let token = request["spec"]["token"].as_str().unwrap_or_default();
    let user = if token.is_empty() {
        None
    } else {
        owner.authenticate(gateway, token).await
    };
    let status = match user {
        Some(name) => json!({"authenticated": true,
            "user": {"username": name, "groups": ["system:masters"]}}),
        None => json!({"authenticated": false}),
    };
    let out = json!({"apiVersion": "authentication.k8s.io/v1", "kind": "TokenReview",
        "status": status})
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
        out.len()
    );
    stream.write_all(response.as_bytes()).await.map_err(io)?;
    stream.shutdown().await.map_err(io)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn credentials_and_kubeconfig() {
        let k3s = "clusters:\n- cluster:\n    certificate-authority-data: Q0E=\n    server: https://127.0.0.1:6443\nusers:\n- user:\n    client-certificate-data: Q1JU\n    client-key-data: S0VZ\n";
        let c = parse_credentials(k3s, 4000).unwrap();
        assert_eq!(
            (c.ca.as_str(), c.certificate.as_str(), c.key.as_str()),
            ("Q0E=", "Q1JU", "S0VZ")
        );
        let kc: Value =
            serde_json::from_str(&c.kubeconfig("n\"\n", "u", c.certificate_user())).unwrap();
        assert_eq!(kc["clusters"][0]["name"], "n\"\n");
        assert_eq!(
            kc["clusters"][0]["cluster"]["server"],
            "https://127.0.0.1:4000"
        );
        assert!(parse_credentials("client-key-data: a b", 1).is_none());
    }

    #[test]
    fn only_valid_labels_reach_kubectl() {
        assert!(valid_label("eks.amazonaws.com/nodegroup", "ng-1"));
        assert!(valid_label("team", ""));
        for (k, v) in [
            ("-x", "a"),
            ("a b", "c"),
            ("a", "b c"),
            ("a/b/c", "d"),
            ("", "v"),
        ] {
            assert!(!valid_label(k, v), "{k}={v}");
        }
        let old = BTreeMap::from([("a".into(), "1".into()), ("b".into(), "2".into())]);
        let new = BTreeMap::from([("a".into(), "3".into())]);
        assert_eq!(label_command(&old, &new)[5..], ["a=3", "b-"]);
    }

    #[tokio::test]
    async fn a_token_cannot_add_lines_to_the_request_it_is_judged_with() {
        let gateway = Gateway("127.0.0.1:9".parse().unwrap());
        let bad = [("authorization", "Bearer a\r\nx-mcle-sandbox: other")];
        assert_eq!(gateway.status("GET", "h", "/", &bad, "").await, None);
        assert_eq!(gateway.status("GET", "h", "/a b", &[], "").await, None);
    }
}
