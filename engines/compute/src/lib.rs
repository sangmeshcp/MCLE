#![forbid(unsafe_code)]
//! Long-running workloads (RFC 0009): desired state, reconciled with containers.
//!
//! A workload is a group of containers that share one network namespace, run `replicas` times.
//! Facades map their cloud's shapes onto [`WorkloadSpec`]; they keep the desired state in their
//! own records and apply it again when state is restored. A workload lives only as long as the
//! marker the engine writes for it in the state store, so a reset or a sandbox that expires
//! takes its containers with it.

pub mod app;
pub mod cluster;
pub mod ingress;

use bytes::Bytes;
use mcle_runtime::{container, ContainerHost, Functions};
use mcle_sdk::error::ErrorKind;
use mcle_sdk::traits::{ContainerSpec, ImageRef, Mount, Network, RegistryAuth};
use mcle_sdk::{Clock, CloudError, Host, SandboxId, StateStore};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

/// The most containers one instance may have.
pub const MAX_CONTAINERS: usize = 10;
/// The most instances of one workload that run at once.
pub const MAX_REPLICAS: u32 = 20;
/// The most instances MCLE runs at once, over all workloads.
pub const MAX_INSTANCES: usize = 100;
/// The most tasks one job may have.
pub const MAX_JOB_TASKS: u32 = 1000;
const HISTORY: usize = 100;
const MARKER: &str = "compute-live";
const MAX_LINE: usize = 64 * 1024;

/// What a facade answers, in its own shape, where a workload would have to run and cannot.
pub const NEEDS_SIDECARS: &str =
    "This runs a container. Start MCLE with --sidecars <docker|podman> (MCLE_SIDECARS) to run it.";

#[derive(Clone, Debug, Default)]
pub struct ContainerDef {
    pub name: String,
    /// The image, command, environment and limits. The engine sets the network.
    pub spec: ContainerSpec,
    /// The instance stops when an essential container exits.
    pub essential: bool,
    /// `uid[:gid]` or a name, where the request gives one.
    pub user: Option<String>,
    /// Directories MCLE made for the container; never taken from a request.
    pub mounts: Vec<Mount>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Restart {
    /// A service: an instance that exits is replaced.
    #[default]
    Always,
    /// A job: `replicas` tasks, each tried again this many times until it exits with 0.
    OnFailure(u32),
    /// Tasks that run once.
    Never,
}

/// A document only the workload's own containers can fetch, such as its credentials.
#[derive(Clone, Debug)]
pub struct Served {
    /// The variable that receives its URL.
    pub env: String,
    pub body: Bytes,
}

/// What a facade is told about its workload's instances.
#[async_trait::async_trait]
pub trait Observer: Send + Sync + 'static {
    async fn log(&self, instance: &str, container: &str, lines: Vec<String>) {
        let _ = (instance, container, lines);
    }

    /// An instance of the current revision stopped, by itself or through [`Compute::stop`].
    async fn stopped(&self, status: &InstanceStatus) {
        let _ = status;
    }
}

#[derive(Clone, Default)]
pub struct WorkloadSpec {
    pub containers: Vec<ContainerDef>,
    pub replicas: u32,
    pub ingress_port: Option<u16>,
    pub restart: Restart,
    /// How many tasks of a job run at once; 0 takes the most allowed.
    pub parallelism: u32,
    pub served: Vec<Served>,
    /// Applying another revision replaces the running instances.
    pub revision: String,
    pub observer: Option<Arc<dyn Observer>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Pending,
    Running,
    Stopped,
}

#[derive(Clone, Debug)]
pub struct InstanceStatus {
    /// 32 hexadecimal digits.
    pub id: String,
    pub phase: Phase,
    pub ip: Option<IpAddr>,
    pub created: SystemTime,
    pub started: Option<SystemTime>,
    pub stopped: Option<SystemTime>,
    /// Exit codes by container, for those that exited by themselves.
    pub exit_codes: Vec<(String, i32)>,
    /// Why it stopped.
    pub reason: Option<String>,
    /// Stopped on request.
    pub cancelled: bool,
}

impl InstanceStatus {
    pub fn succeeded(&self) -> bool {
        self.phase == Phase::Stopped
            && !self.cancelled
            && !self.exit_codes.is_empty()
            && self.exit_codes.iter().all(|(_, c)| *c == 0)
    }
}

#[derive(Clone, Debug, Default)]
pub struct WorkloadStatus {
    pub desired: u32,
    pub running: u32,
    pub pending: u32,
    /// Tasks of a job that ended.
    pub succeeded: u32,
    pub failed: u32,
    /// Why the last instance that failed did.
    pub failure: Option<String>,
    /// Where each running instance serves its ingress port.
    pub upstreams: Vec<SocketAddr>,
    /// Live instances, then those that stopped, newest last.
    pub instances: Vec<InstanceStatus>,
}

impl WorkloadStatus {
    /// Whether a job has no more to do.
    pub fn finished(&self) -> bool {
        self.running + self.pending == 0 && self.succeeded + self.failed >= self.desired
    }
}

#[async_trait::async_trait]
pub trait ComputeEngine {
    /// Makes `key` run `spec`, keeping instances that already match it.
    async fn apply(&self, sb: &SandboxId, key: &str, spec: WorkloadSpec) -> Result<(), CloudError>;
    fn status(&self, sb: &SandboxId, key: &str) -> Option<WorkloadStatus>;
    /// Starts `spec` afresh under `key` and returns the id of its first instance.
    async fn run_job(
        &self,
        sb: &SandboxId,
        key: &str,
        spec: WorkloadSpec,
    ) -> Result<String, CloudError>;
    async fn delete(&self, sb: &SandboxId, key: &str);
    /// Starts a Kubernetes cluster under `key`; does nothing if it is already running.
    fn create_cluster(
        &self,
        sb: &SandboxId,
        key: &str,
        data: serde_json::Value,
        owner: Arc<dyn cluster::ClusterOwner>,
    );
    fn cluster_status(&self, sb: &SandboxId, key: &str) -> Option<cluster::ClusterStatus>;
    /// The administrator credentials of a cluster that is ready.
    fn cluster_credentials(
        &self,
        sb: &SandboxId,
        key: &str,
    ) -> Result<cluster::Credentials, CloudError>;
    fn delete_cluster(&self, sb: &SandboxId, key: &str);
}

struct Live {
    status: InstanceStatus,
    cancel: watch::Sender<bool>,
    attempt: u32,
    since: Instant,
}

struct Work {
    spec: Arc<WorkloadSpec>,
    generation: u64,
    live: Vec<Live>,
    history: VecDeque<InstanceStatus>,
    /// Job tasks handed out so far, and those waiting to be tried again (by attempt).
    taken: u32,
    retries: Vec<u32>,
    succeeded: u32,
    failed: u32,
    failures_in_a_row: u32,
    not_before: Instant,
    failure: Option<String>,
}

type Key = (String, String);

struct Shared {
    containers: Option<Arc<ContainerHost>>,
    state: Arc<dyn StateStore>,
    clock: Arc<dyn Clock>,
    /// Tells this instance's markers from those an imported snapshot holds.
    nonce: String,
    ids: Arc<dyn mcle_sdk::IdGen>,
    work: Mutex<HashMap<Key, Work>>,
    /// Names other services reach a workload's port by, such as a target group.
    published: Mutex<HashMap<Key, (String, u16)>>,
    clusters: Mutex<HashMap<Key, cluster::Cluster>>,
    generation: AtomicU64,
    turn: AtomicU64,
}

/// The compute engine of one instance.
pub struct Compute {
    shared: Arc<Shared>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn key_of(sb: &SandboxId, key: &str) -> Key {
    (sb.0.clone(), key.to_string())
}

fn invalid(msg: impl Into<String>) -> CloudError {
    CloudError::invalid(msg.into())
}

/// The image a workload runs. A reference to this instance's registry, or to a host
/// `cloud_registry` accepts, is pulled from the sandbox's repository in MCLE with a token of
/// MCLE's own.
pub fn image(sb: &SandboxId, reference: &str, cloud_registry: impl Fn(&str) -> bool) -> ImageRef {
    let local = reference.split_once('/').and_then(|(host, path)| {
        (cloud_registry(host) || mcle_engine_registry::is_endpoint(host))
            .then(|| mcle_engine_registry::local_pull(sb, path))
            .flatten()
    });
    match local {
        Some((reference, token)) => ImageRef {
            reference,
            auth: Some(RegistryAuth {
                username: token.clone(),
                password: token,
            }),
        },
        None => ImageRef {
            reference: reference.to_string(),
            auth: None,
        },
    }
}

/// Refuses what no engine here may be given.
pub fn check(spec: &WorkloadSpec) -> Result<(), CloudError> {
    if spec.containers.is_empty() || spec.containers.len() > MAX_CONTAINERS {
        return Err(invalid(format!(
            "A workload has 1 to {MAX_CONTAINERS} containers"
        )));
    }
    let limit = match spec.restart {
        Restart::Always => MAX_REPLICAS,
        _ => MAX_JOB_TASKS,
    };
    if spec.replicas > limit {
        return Err(invalid(format!("MCLE runs at most {limit} of these")));
    }
    for c in &spec.containers {
        if !container::valid_image(&c.spec.image.reference) {
            return Err(invalid(format!(
                "`{}` is not an image reference",
                c.spec.image.reference
            )));
        }
        for (k, v) in &c.spec.env {
            let name = !k.is_empty()
                && !k.starts_with(|c: char| c.is_ascii_digit())
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !name || v.contains(['\n', '\r', '\0']) {
                return Err(invalid(format!(
                    "MCLE cannot set the environment variable `{}`: its name needs letters, \
                     digits and `_`, and its value one line",
                    k.chars().take(64).collect::<String>()
                )));
            }
        }
        if let Some(u) = &c.user {
            let ok = !u.is_empty()
                && u.len() <= 64
                && u.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c));
            if !ok {
                return Err(invalid("The container user is not a user name or id"));
            }
        }
    }
    Ok(())
}

impl Compute {
    pub fn of(host: &Host) -> Arc<Compute> {
        host.extension(|| {
            let containers = Functions::of(host).containers().map(|c| c.host().clone());
            Compute {
                shared: Arc::new(Shared {
                    containers,
                    state: host.state.clone(),
                    clock: host.clock.clone(),
                    nonce: host.ids.uuid().to_string(),
                    ids: host.ids.clone(),
                    work: Mutex::default(),
                    published: Mutex::default(),
                    clusters: Mutex::default(),
                    generation: AtomicU64::new(0),
                    turn: AtomicU64::new(0),
                }),
            }
        })
    }

    /// Whether workloads can run: only with `--sidecars`.
    pub fn available(&self) -> bool {
        self.shared.containers.is_some()
    }

    /// The error for a workload that cannot run here.
    pub fn unavailable() -> CloudError {
        CloudError::new(ErrorKind::NotImplemented, NEEDS_SIDECARS)
    }

    /// Stops the instances of `key` and keeps what is known of them.
    pub fn stop(&self, sb: &SandboxId, key: &str) {
        let k = key_of(sb, key);
        if let Some(w) = lock(&self.shared.work).get_mut(&k) {
            let mut spec = (*w.spec).clone();
            spec.replicas = 0;
            w.spec = Arc::new(spec);
            w.retries.clear();
            for l in &mut w.live {
                l.status.cancelled = true;
                l.cancel.send_replace(true);
            }
        }
    }

    /// Stops one instance; a service replaces it.
    pub fn stop_instance(&self, sb: &SandboxId, key: &str, instance: &str) -> bool {
        let k = key_of(sb, key);
        let mut work = lock(&self.shared.work);
        let Some(l) = work
            .get_mut(&k)
            .and_then(|w| w.live.iter_mut().find(|l| l.status.id == instance))
        else {
            return false;
        };
        l.status.cancelled = true;
        l.cancel.send_replace(true);
        true
    }

    /// Makes `name` stand for `port` of the instances of `key`, until the workload is deleted.
    pub fn publish(&self, sb: &SandboxId, name: &str, key: &str, port: u16) {
        lock(&self.shared.published).insert(key_of(sb, name), (key.to_string(), port));
    }

    pub fn unpublish(&self, sb: &SandboxId, name: &str) {
        lock(&self.shared.published).remove(&key_of(sb, name));
    }

    /// The workload and port `name` stands for.
    pub fn published(&self, sb: &SandboxId, name: &str) -> Option<(String, u16)> {
        lock(&self.shared.published).get(&key_of(sb, name)).cloned()
    }

    /// The address of one running instance's `port`, taking turns; waits while one is starting.
    pub async fn upstream(
        &self,
        sb: &SandboxId,
        key: &str,
        port: Option<u16>,
        wait: Duration,
    ) -> Option<SocketAddr> {
        let deadline = Instant::now() + wait;
        loop {
            let status = self.status(sb, key)?;
            let ready: Vec<SocketAddr> = status
                .instances
                .iter()
                .filter(|i| i.phase == Phase::Running)
                .filter_map(|i| i.ip)
                .filter_map(|ip| {
                    let port = port.or_else(|| status.upstreams.first().map(SocketAddr::port))?;
                    Some(SocketAddr::new(ip, port))
                })
                .collect();
            if !ready.is_empty() {
                let n = self.shared.turn.fetch_add(1, Ordering::Relaxed);
                return ready.get((n % ready.len() as u64) as usize).copied();
            }
            if status.desired == 0 || Instant::now() > deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn start(
        &self,
        sb: &SandboxId,
        key: &str,
        spec: WorkloadSpec,
        fresh: bool,
    ) -> Result<(), CloudError> {
        if !self.available() {
            return Err(Self::unavailable());
        }
        check(&spec)?;
        let s = &self.shared;
        let k = key_of(sb, key);
        let mut work = lock(&s.work);
        if let Some(w) = work.get_mut(&k) {
            if !fresh && w.spec.revision == spec.revision && marked(s, &k, w.generation) {
                w.spec = Arc::new(spec);
                return Ok(());
            }
            for l in &w.live {
                l.cancel.send_replace(true);
            }
        }
        let history = work.remove(&k).map(|w| w.history).unwrap_or_default();
        let generation = s.generation.fetch_add(1, Ordering::SeqCst) + 1;
        s.state.put(
            MARKER,
            sb,
            key,
            json!({"owner": s.nonce, "generation": generation}),
        );
        work.insert(
            k.clone(),
            Work {
                spec: Arc::new(spec),
                generation,
                live: Vec::new(),
                history: if fresh { VecDeque::new() } else { history },
                taken: 0,
                retries: Vec::new(),
                succeeded: 0,
                failed: 0,
                failures_in_a_row: 0,
                not_before: Instant::now(),
                failure: None,
            },
        );
        // The first instances exist before this returns, so that they can be described.
        fill(s, &k, &mut work);
        drop(work);
        tokio::spawn(supervise(Arc::downgrade(s), k, generation));
        Ok(())
    }
}

#[async_trait::async_trait]
impl ComputeEngine for Compute {
    async fn apply(&self, sb: &SandboxId, key: &str, spec: WorkloadSpec) -> Result<(), CloudError> {
        self.start(sb, key, spec, false)
    }

    fn status(&self, sb: &SandboxId, key: &str) -> Option<WorkloadStatus> {
        let k = key_of(sb, key);
        let work = lock(&self.shared.work);
        let w = work.get(&k)?;
        // A reset removed it, though the supervisor has not noticed yet.
        if !marked(&self.shared, &k, w.generation) {
            return None;
        }
        let mut out = WorkloadStatus {
            desired: w.spec.replicas,
            succeeded: w.succeeded,
            failed: w.failed,
            failure: w.failure.clone(),
            ..Default::default()
        };
        for l in &w.live {
            match l.status.phase {
                Phase::Running => out.running += 1,
                _ => out.pending += 1,
            }
            if let (Phase::Running, Some(ip), Some(port)) =
                (l.status.phase, l.status.ip, w.spec.ingress_port)
            {
                out.upstreams.push(SocketAddr::new(ip, port));
            }
        }
        out.instances = w
            .history
            .iter()
            .cloned()
            .chain(w.live.iter().map(|l| l.status.clone()))
            .collect();
        Some(out)
    }

    async fn run_job(
        &self,
        sb: &SandboxId,
        key: &str,
        spec: WorkloadSpec,
    ) -> Result<String, CloudError> {
        self.start(sb, key, spec, true)?;
        let first = lock(&self.shared.work)
            .get(&key_of(sb, key))
            .and_then(|w| w.live.first().map(|l| l.status.id.clone()));
        first.ok_or_else(|| {
            CloudError::new(
                ErrorKind::Throttled,
                format!("MCLE runs at most {MAX_INSTANCES} container groups at once"),
            )
        })
    }

    async fn delete(&self, sb: &SandboxId, key: &str) {
        let k = key_of(sb, key);
        self.shared.state.delete(MARKER, sb, key);
        lock(&self.shared.published).retain(|(s, _), (target, _)| *s != k.0 || *target != k.1);
        if let Some(w) = lock(&self.shared.work).remove(&k) {
            for l in &w.live {
                l.cancel.send_replace(true);
            }
        }
    }

    fn create_cluster(
        &self,
        sb: &SandboxId,
        key: &str,
        data: serde_json::Value,
        owner: Arc<dyn cluster::ClusterOwner>,
    ) {
        cluster::create(&self.shared, sb, key, data, owner);
    }

    fn cluster_status(&self, sb: &SandboxId, key: &str) -> Option<cluster::ClusterStatus> {
        cluster::status(&self.shared, sb, key)
    }

    fn cluster_credentials(
        &self,
        sb: &SandboxId,
        key: &str,
    ) -> Result<cluster::Credentials, CloudError> {
        cluster::credentials(&self.shared, sb, key)
    }

    fn delete_cluster(&self, sb: &SandboxId, key: &str) {
        cluster::delete(&self.shared, sb, key);
    }
}

fn marked(s: &Shared, k: &Key, generation: u64) -> bool {
    s.state
        .get(MARKER, &SandboxId(k.0.clone()), &k.1)
        .is_some_and(|m| m["owner"] == s.nonce.as_str() && m["generation"] == generation)
}

/// Starts instances until the workload has what it wants.
fn fill(s: &Arc<Shared>, k: &Key, work: &mut HashMap<Key, Work>) {
    let mut total: usize = work.values().map(|w| w.live.len()).sum();
    let Some(w) = work.get_mut(k) else { return };
    if Instant::now() < w.not_before {
        return;
    }
    loop {
        let attempt = match w.spec.restart {
            Restart::Always => {
                if w.live.len() >= w.spec.replicas as usize {
                    break;
                }
                0
            }
            _ => {
                let most = match w.spec.parallelism {
                    0 => MAX_REPLICAS,
                    n => n.min(MAX_REPLICAS),
                };
                if w.live.len() >= most as usize
                    || (w.retries.is_empty() && w.taken >= w.spec.replicas)
                {
                    break;
                }
                w.retries.last().copied().unwrap_or(0)
            }
        };
        if total >= MAX_INSTANCES {
            w.failure = Some(format!(
                "MCLE runs at most {MAX_INSTANCES} container groups at once"
            ));
            break;
        }
        if w.spec.restart != Restart::Always && w.retries.pop().is_none() {
            w.taken += 1;
        }
        let id = s.ids.uuid().simple().to_string();
        let (cancel, cancelled) = watch::channel(false);
        w.live.push(Live {
            status: InstanceStatus {
                id: id.clone(),
                phase: Phase::Pending,
                ip: None,
                created: s.clock.now().into(),
                started: None,
                stopped: None,
                exit_codes: Vec::new(),
                reason: None,
                cancelled: false,
            },
            cancel,
            attempt,
            since: Instant::now(),
        });
        total += 1;
        tokio::spawn(instance(
            s.clone(),
            k.clone(),
            w.generation,
            id,
            w.spec.clone(),
            cancelled,
        ));
    }
    // A service that was scaled down stops its newest instances.
    if w.spec.restart == Restart::Always {
        let keep = w.spec.replicas as usize;
        let mut kept = 0;
        for l in &mut w.live {
            if l.status.cancelled {
                continue;
            }
            kept += 1;
            if kept > keep {
                l.status.cancelled = true;
                l.cancel.send_replace(true);
            }
        }
    }
}

async fn supervise(shared: Weak<Shared>, k: Key, generation: u64) {
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let Some(s) = shared.upgrade() else { return };
        let closed = s.containers.as_ref().is_none_or(|c| c.closed());
        let mut work = lock(&s.work);
        if work.get(&k).is_none_or(|w| w.generation != generation) {
            return;
        }
        if closed || !marked(&s, &k, generation) {
            if let Some(w) = work.remove(&k) {
                for l in &w.live {
                    l.cancel.send_replace(true);
                }
            }
            lock(&s.published).retain(|(sb, _), (target, _)| *sb != k.0 || *target != k.1);
            return;
        }
        fill(&s, &k, &mut work);
    }
}

/// Records how an instance ended; `None` when its workload has been replaced or removed.
fn ended(s: &Shared, k: &Key, generation: u64, id: &str, exit: Exit) -> Option<InstanceStatus> {
    let mut work = lock(&s.work);
    let w = work
        .get_mut(k)
        .filter(|w| w.generation == generation && marked(s, k, generation))?;
    let at = w.live.iter().position(|l| l.status.id == id)?;
    let live = w.live.remove(at);
    let mut status = live.status;
    status.phase = Phase::Stopped;
    status.stopped = Some(s.clock.now().into());
    status.exit_codes = exit.codes;
    status.reason = exit.reason.or_else(|| {
        status
            .cancelled
            .then(|| "The instance was stopped on request".to_string())
    });
    let ok = status.succeeded();
    if !status.cancelled {
        if !ok {
            w.failure = status.reason.clone();
        }
        match w.spec.restart {
            Restart::Always => {
                w.failures_in_a_row = if live.since.elapsed() > Duration::from_secs(10) {
                    1
                } else {
                    w.failures_in_a_row.saturating_add(1)
                };
                let wait = 250u64 << w.failures_in_a_row.min(7);
                w.not_before = Instant::now() + Duration::from_millis(wait.min(30_000));
            }
            Restart::OnFailure(most) if !ok && live.attempt < most => {
                w.retries.push(live.attempt + 1);
            }
            _ if ok => w.succeeded += 1,
            _ => w.failed += 1,
        }
    }
    w.history.push_back(status.clone());
    while w.history.len() > HISTORY {
        w.history.pop_front();
    }
    Some(status)
}

#[derive(Default)]
struct Exit {
    codes: Vec<(String, i32)>,
    reason: Option<String>,
}

async fn instance(
    s: Arc<Shared>,
    k: Key,
    generation: u64,
    id: String,
    spec: Arc<WorkloadSpec>,
    mut cancel: watch::Receiver<bool>,
) {
    let Some(host) = s.containers.clone() else {
        return;
    };
    let mut started: Vec<String> = Vec::new();
    let mut helpers: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut logs: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let exit = match run_instance(
        &s,
        &host,
        (&k, generation, &id),
        &spec,
        &mut cancel,
        &mut started,
        &mut helpers,
        &mut logs,
    )
    .await
    {
        Ok(exit) => exit,
        Err(why) => Exit {
            codes: Vec::new(),
            reason: Some(why),
        },
    };
    // The output is read before the containers go.
    for task in &mut logs {
        let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
    }
    let ids: Vec<String> = started.into_iter().filter(|c| host.take(c)).collect();
    if !ids.is_empty() {
        container::remove(host.backend().cli(), &ids).await;
    }
    for task in helpers.into_iter().chain(logs) {
        task.abort();
    }
    if let Some(status) = ended(&s, &k, generation, &id, exit) {
        if let Some(observer) = &spec.observer {
            observer.stopped(&status).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_instance(
    s: &Arc<Shared>,
    host: &Arc<ContainerHost>,
    (k, generation, id): (&Key, u64, &str),
    spec: &WorkloadSpec,
    cancel: &mut watch::Receiver<bool>,
    started: &mut Vec<String>,
    helpers: &mut Vec<tokio::task::JoinHandle<()>>,
    logs: &mut Vec<tokio::task::JoinHandle<()>>,
) -> Result<Exit, String> {
    let stopped = |cancel: &watch::Receiver<bool>| *cancel.borrow() || host.closed();
    for c in &spec.containers {
        if stopped(cancel) {
            return Ok(Exit::default());
        }
        host.pull(&c.spec.image)
            .await
            .map_err(|e| format!("CannotPullContainerError: {e}"))?;
    }
    let starting = host.starting();
    if stopped(cancel) {
        return Ok(Exit::default());
    }
    let (network, gateway, proxy) = host.network().await?;

    // The addresses allowed to fetch this instance's documents.
    let (address, addresses) = watch::channel(None::<IpAddr>);
    let mut urls = Vec::new();
    for doc in &spec.served {
        let listener = TcpListener::bind((gateway, 0))
            .await
            .map_err(|e| format!("cannot listen on {gateway}: {e}"))?;
        let at = listener.local_addr().map_err(|e| e.to_string())?;
        let path = format!("/v2/credentials/{}", s.ids.uuid().simple());
        urls.push((doc.env.clone(), format!("http://{at}{path}")));
        helpers.push(tokio::spawn(serve_document(
            listener,
            path,
            doc.body.clone(),
            addresses.clone(),
        )));
    }

    for (n, c) in spec.containers.iter().enumerate() {
        if stopped(cancel) {
            return Ok(Exit::default());
        }
        let mut run = c.spec.clone();
        for v in run.env.values_mut() {
            *v = host.reachable(v, gateway, proxy);
        }
        run.env.extend(urls.iter().cloned());
        run.labels
            .insert("mcle.key".into(), format!("{}|{}|{id}", k.0, k.1));
        run.ports.clear();
        run.mounts.clone_from(&c.mounts);
        run.hardened = false;
        run.network = match started.first() {
            Some(first) => Network::SharedWith(first.clone()),
            None => Network::Named(network.clone()),
        };
        let mut options = vec![
            "--security-opt=no-new-privileges".to_string(),
            "--cap-drop=NET_RAW".to_string(),
        ];
        if let Some(u) = &c.user {
            options.push(format!("--user={u}"));
        }
        let cid = host
            .backend()
            .start_local_with(&run, &options)
            .await
            .map_err(|e| format!("CannotStartContainerError: {}: {e}", c.name))?;
        host.register(&cid, &format!("compute|{}|{}|{n}", k.0, k.1));
        started.push(cid);
    }
    drop(starting);
    let first = started.first().cloned().ok_or("no container")?;
    // A container that has already exited has no address; its exit is read below.
    let ip = host.backend().address(&first).await.ok();
    if let Some(ip) = ip {
        host.set_address(&first, ip);
        address.send_replace(Some(ip));
    }
    if let Some(sink) = &spec.observer {
        for (cid, c) in started.iter().zip(&spec.containers) {
            logs.push(follow(host, cid, id, &c.name, sink.clone()));
        }
    }
    {
        let mut work = lock(&s.work);
        if let Some(l) = work
            .get_mut(k)
            .filter(|w| w.generation == generation)
            .and_then(|w| w.live.iter_mut().find(|l| l.status.id == id))
        {
            l.status.phase = Phase::Running;
            l.status.ip = ip;
            l.status.started = Some(s.clock.now().into());
        }
    }

    let (tx, mut exits) = mpsc::channel(started.len().max(1));
    for (n, cid) in started.iter().enumerate() {
        let (backend, cid, tx) = (host.backend().clone(), cid.clone(), tx.clone());
        helpers.push(tokio::spawn(async move {
            let code = backend.wait(&cid).await;
            let _ = tx.send((n, code)).await;
        }));
    }
    drop(tx);
    let mut exit = Exit::default();
    let mut left = started.len();
    while left > 0 {
        tokio::select! {
            () = asked_to_stop(cancel) => break,
            next = exits.recv() => {
                let Some((n, code)) = next else { break };
                left -= 1;
                let Some(c) = spec.containers.get(n) else { break };
                exit.codes.push((c.name.clone(), code));
                if c.essential {
                    let tail = match started.get(n) {
                        Some(cid) if code != 0 => {
                            host.backend().output(cid, 20).await.unwrap_or_default()
                        }
                        _ => String::new(),
                    };
                    let tail: String = tail.trim().chars().take(2000).collect();
                    let tail = if tail.is_empty() { tail } else { format!(": {tail}") };
                    exit.reason = Some(format!(
                        "Essential container {} exited with code {code}{tail}",
                        c.name
                    ));
                    break;
                }
            }
        }
    }
    Ok(exit)
}

/// Returns once the instance is to stop.
async fn asked_to_stop(cancel: &mut watch::Receiver<bool>) {
    let _ = cancel.wait_for(|c| *c).await;
}

/// Sends a container's output to `sink` in batches.
fn follow(
    host: &ContainerHost,
    container: &str,
    instance: &str,
    name: &str,
    sink: Arc<dyn Observer>,
) -> tokio::task::JoinHandle<()> {
    let child = host.backend().follow(container);
    let (instance, name) = (instance.to_string(), name.to_string());
    tokio::spawn(async move {
        let Ok(mut child) = child else { return };
        let (tx, mut rx) = mpsc::channel::<String>(1024);
        let read = |out: Box<dyn tokio::io::AsyncRead + Send + Unpin>, tx: mpsc::Sender<String>| {
            tokio::spawn(async move {
                let mut reader = BufReader::new(out);
                loop {
                    let mut line = Vec::new();
                    let mut limited = (&mut reader).take(MAX_LINE as u64);
                    match limited.read_until(b'\n', &mut line).await {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                    let text = String::from_utf8_lossy(&line).trim_end().to_string();
                    if tx.send(text).await.is_err() {
                        return;
                    }
                }
            })
        };
        if let Some(out) = child.stdout.take() {
            read(Box::new(out), tx.clone());
        }
        if let Some(err) = child.stderr.take() {
            read(Box::new(err), tx.clone());
        }
        drop(tx);
        while let Some(line) = rx.recv().await {
            let mut lines = vec![line];
            tokio::time::sleep(Duration::from_millis(100)).await;
            while lines.len() < 500 {
                match rx.try_recv() {
                    Ok(l) => lines.push(l),
                    Err(_) => break,
                }
            }
            sink.log(&instance, &name, lines).await;
        }
    })
}

/// Answers `GET path` with `body`, for the instance's own address only.
async fn serve_document(
    listener: TcpListener,
    path: String,
    body: Bytes,
    address: watch::Receiver<Option<IpAddr>>,
) {
    while let Ok((stream, peer)) = listener.accept().await {
        let (path, body, mut address) = (path.clone(), body.clone(), address.clone());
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
                let _ = tokio::time::timeout(Duration::from_secs(10), answer(stream, &path, &body))
                    .await;
            }
        });
    }
}

async fn answer(mut stream: TcpStream, path: &str, body: &[u8]) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await?;
        if n == 0 || head.len() + n > 16 * 1024 {
            return Ok(());
        }
        head.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
    let line = String::from_utf8_lossy(&head);
    let found = line.split_whitespace().take(2).eq(["GET", path]);
    let (status, body) = if found {
        ("200 OK", body)
    } else {
        ("404 Not Found", &b"{}"[..])
    };
    let out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(out.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.shutdown().await
}
