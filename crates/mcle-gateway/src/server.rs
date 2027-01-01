use crate::pipeline::ResetConnection;
use bytes::Bytes;
use http::{Request, Response};
use http_body_util::{BodyExt, Either, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use hyper_util::server::graceful::GracefulShutdown;
use mcle_core::coverage::{CoverageRecorder, Strict};
use mcle_core::faults::FaultSet;
use mcle_core::sandbox::SandboxRegistry;
use mcle_grpc::GrpcBody;
use mcle_iam::IamEngine;
use mcle_sdk::{
    AuthzEvaluator, CloudAdapter, Host, IamMode, PipelineLayer, SandboxId, ServiceFacade,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::IoSlice;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

#[derive(Clone, Debug, Default)]
pub struct TlsSettings {
    /// Where the CA key and certificate persist; `None` makes the CA ephemeral.
    pub ca_dir: Option<std::path::PathBuf>,
    /// Extra names added to every leaf certificate.
    pub extra_hosts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct GatewayConfig {
    pub iam: IamMode,
    pub strict: Option<Strict>,
    pub seed: u64,
    /// Serve HTTPS on the same port (detected per connection) when set.
    pub tls: Option<TlsSettings>,
    /// Fixed JSON answers to `GET` and `HEAD` on exact paths, served ahead of the cloud
    /// adapters and left out of coverage.
    pub static_json: BTreeMap<String, serde_json::Value>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        GatewayConfig {
            iam: IamMode::Audit,
            strict: None,
            seed: 0,
            tls: None,
            static_json: BTreeMap::new(),
        }
    }
}

#[derive(Default, Clone)]
pub struct Plugins {
    pub adapters: Vec<Arc<dyn CloudAdapter>>,
    pub services: Vec<Arc<dyn ServiceFacade>>,
    pub evaluators: Vec<Arc<dyn AuthzEvaluator>>,
    pub layers: Vec<Arc<dyn PipelineLayer>>,
}

pub struct Gateway {
    pub(crate) host: Host,
    pub(crate) plugins: Plugins,
    pub(crate) iam: IamEngine,
    pub(crate) faults: FaultSet,
    pub(crate) coverage: CoverageRecorder,
    pub(crate) requests: crate::requests::RequestLog,
    pub(crate) provisioner: std::sync::OnceLock<Arc<dyn crate::Provisioner>>,
    snapshot_hooks: std::sync::OnceLock<Arc<dyn crate::SnapshotHooks>>,
    pub(crate) owner_key: std::sync::OnceLock<String>,
    pub(crate) sandboxes: SandboxRegistry,
    pub(crate) config: GatewayConfig,
    pub(crate) ready: AtomicBool,
    ready_held: AtomicBool,
    pub(crate) ports: std::sync::RwLock<BTreeMap<String, u16>>,
    held_restore: std::sync::Mutex<Option<Vec<SandboxId>>>,
    wire: std::sync::RwLock<Vec<Arc<dyn mcle_sdk::WireServer>>>,
    pub(crate) tls: Option<(Arc<crate::tls::LocalCa>, tokio_rustls::TlsAcceptor)>,
    /// Descriptor pools, built on the first gRPC request.
    pub(crate) grpc: std::sync::OnceLock<Vec<crate::grpc::CloudApi>>,
    /// Becomes true when the listener stops, so open streams can end.
    pub(crate) stopping: watch::Sender<bool>,
    pub(crate) sessions: crate::upgrade::Sessions,
}

/// A connection that can be torn down with a TCP reset instead of an orderly close.
struct Resettable {
    tcp: TcpStream,
    flag: Arc<AtomicBool>,
}

impl Resettable {
    fn new(tcp: TcpStream) -> Self {
        Resettable {
            tcp,
            flag: Arc::default(),
        }
    }
}

impl Drop for Resettable {
    fn drop(&mut self) {
        if self.flag.load(Ordering::SeqCst) {
            let _ = self.tcp.set_zero_linger();
        }
    }
}

impl AsyncRead for Resettable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for Resettable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        // An orderly shutdown would send FIN ahead of the reset.
        if self.flag.load(Ordering::SeqCst) {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}

/// Streams one HTTP/2 connection may have open at once.
const MAX_STREAMS: u32 = 128;

pub struct RunningGateway {
    pub addr: SocketAddr,
    pub gateway: Arc<Gateway>,
    shutdown: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl RunningGateway {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(2), self.task).await;
    }
}

impl Gateway {
    pub fn new(host: Host, plugins: Plugins, config: GatewayConfig) -> Arc<Self> {
        let tls = config.tls.as_ref().and_then(|t| {
            let ca = Arc::new(crate::tls::LocalCa::load_or_create(t.ca_dir.as_deref()).ok()?);
            match crate::tls::server_config(ca.clone(), t.extra_hosts.clone()) {
                Ok(cfg) => Some((ca, tokio_rustls::TlsAcceptor::from(cfg))),
                Err(e) => {
                    tracing::warn!(error = %e, "TLS disabled");
                    None
                }
            }
        });
        let iam = IamEngine::new(config.iam);
        for e in &plugins.evaluators {
            iam.register(e.clone());
        }
        let gateway = Arc::new(Gateway {
            host,
            plugins,
            iam,
            faults: FaultSet::default(),
            coverage: CoverageRecorder::default(),
            requests: Default::default(),
            provisioner: Default::default(),
            snapshot_hooks: Default::default(),
            owner_key: Default::default(),
            sandboxes: SandboxRegistry::default(),
            config,
            ready: AtomicBool::new(false),
            ready_held: AtomicBool::new(false),
            ports: Default::default(),
            held_restore: Default::default(),
            wire: Default::default(),
            tls,
            grpc: Default::default(),
            stopping: watch::Sender::new(false),
            sessions: Default::default(),
        });
        // Only the first gateway built over a host answers its internal calls.
        let _ = gateway
            .host
            .invoker
            .set(Arc::new(crate::invoker::GatewayInvoker::new(&gateway)));
        gateway
    }

    /// The local CA certificate (PEM) when TLS is enabled.
    pub fn ca_pem(&self) -> Option<&str> {
        self.tls.as_ref().map(|(ca, _)| ca.cert_pem.as_str())
    }

    /// The local CA, when TLS is enabled.
    pub fn ca(&self) -> Option<Arc<crate::tls::LocalCa>> {
        self.tls.as_ref().map(|(ca, _)| ca.clone())
    }

    /// Base URL for links in responses; HTTPS when the request arrived over TLS.
    pub(crate) fn public_base(&self, secure: bool) -> String {
        let base = self.host.config().public_base_url;
        match (secure, base.strip_prefix("http://")) {
            (true, Some(rest)) => format!("https://{rest}"),
            _ => base,
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Enables seeding through the management API. Only the first call takes effect.
    pub fn set_provisioner(&self, p: Arc<dyn crate::Provisioner>) {
        let _ = self.provisioner.set(p);
    }

    /// Requests that carry `key` in [`crate::OWNER_HEADER`] skip IAM, so the host can create
    /// resources whatever the policies say. Only the first call takes effect.
    pub fn set_owner_key(&self, key: String) {
        let _ = self.owner_key.set(key);
    }

    /// Keeps `/_mcle/ready` at 503 once served, until [`Gateway::mark_ready`]: the host still has
    /// resources to create.
    pub fn hold_ready(&self) {
        self.ready_held.store(true, Ordering::SeqCst);
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::SeqCst);
    }

    /// Connections held open after an upgrade.
    pub fn open_connections(&self) -> usize {
        self.sessions.len()
    }

    /// Bounds the connections held open at once (default 1024).
    pub fn set_max_connections(&self, max: usize) {
        self.sessions.set_max(max);
    }

    /// Adds host state to snapshots. Only the first call takes effect.
    pub fn set_snapshot_hooks(&self, h: Arc<dyn crate::SnapshotHooks>) {
        let _ = self.snapshot_hooks.set(h);
    }

    pub fn sandboxes(&self) -> &SandboxRegistry {
        &self.sandboxes
    }

    /// The state as an `mcle-state/v1` document.
    pub fn export_snapshot(&self) -> Result<Value, mcle_persist::PersistError> {
        let mut doc = serde_json::to_value(mcle_persist::export(&*self.host.state))
            .map_err(mcle_persist::PersistError::Json)?;
        if let Some(h) = self.snapshot_hooks.get() {
            doc["host"] = h.export(self);
        }
        Ok(doc)
    }

    /// Replaces the state with a snapshot document; returns how many partitions it held.
    pub fn import_snapshot(&self, mut doc: Value) -> Result<usize, mcle_persist::PersistError> {
        let host = doc
            .as_object_mut()
            .and_then(|o| o.remove("host"))
            .unwrap_or_default();
        let snap = mcle_persist::parse(doc)?;
        let n = snap.partitions.len();
        let sandboxes: BTreeSet<String> = snap
            .partitions
            .iter()
            .map(|p| p.sandbox.0.clone())
            .collect();
        mcle_persist::import(&*self.host.state, snap);
        self.sessions.close(None);
        if let Some(h) = self.snapshot_hooks.get() {
            h.restore(self, &host);
        }
        self.restored(sandboxes.into_iter().map(SandboxId).collect());
        Ok(n)
    }

    /// Tells services that state was replaced. Before the listener is up the call is held for
    /// [`Self::serve`], so that resumed work finds the emulator answering.
    fn restored(&self, sandboxes: Vec<SandboxId>) {
        let mut held = self.held_restore.lock().unwrap_or_else(|p| p.into_inner());
        if self.port("http").is_none() {
            *held = Some(sandboxes);
            return;
        }
        drop(held);
        for s in &self.plugins.services {
            s.restored(&sandboxes);
        }
    }

    /// Records a handled call for the coverage report and `/_mcle/requests`.
    pub(crate) fn record(
        &self,
        entry: mcle_core::coverage::CoverageEntry,
        principal: &str,
        resource: Option<&str>,
        started: std::time::Instant,
    ) {
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let now = self.host.clock.now();
        self.requests
            .push(&entry, principal, resource, now, duration_ms);
        self.coverage.record(entry);
    }

    /// Calls `f` for every service and listening wire server that can be inspected.
    pub(crate) fn each_inspector(&self, mut f: impl FnMut(&dyn mcle_sdk::Inspector)) {
        for s in &self.plugins.services {
            if let Some(i) = s.inspector() {
                f(i);
            }
        }
        let wire = self.wire.read().map(|w| w.clone()).unwrap_or_default();
        for w in &wire {
            if let Some(i) = w.inspector() {
                f(i);
            }
        }
    }

    /// Drops captured history for a reset sandbox, or for all of them, and closes its open
    /// connections. Called once its state is gone, so that closing them runs nothing.
    pub(crate) fn forget_captures(&self, sandbox: Option<&mcle_sdk::SandboxId>) {
        self.sessions.close(sandbox);
        self.each_inspector(|i| i.forget(sandbox));
    }

    pub fn coverage(&self) -> &CoverageRecorder {
        &self.coverage
    }

    pub fn faults(&self) -> &FaultSet {
        &self.faults
    }

    pub fn iam(&self) -> &IamEngine {
        &self.iam
    }

    pub fn adapters(&self) -> &[Arc<dyn CloudAdapter>] {
        &self.plugins.adapters
    }

    pub fn services(&self) -> &[Arc<dyn ServiceFacade>] {
        &self.plugins.services
    }

    /// Binds `addr` for a wire protocol server, runs it in the background and lists its port
    /// in `/_mcle/info` under the server's name.
    pub fn serve_wire(
        &self,
        server: Arc<dyn mcle_sdk::WireServer>,
        addr: SocketAddr,
    ) -> std::io::Result<SocketAddr> {
        let listener = std::net::TcpListener::bind(addr)?;
        let bound = listener.local_addr()?;
        if let Ok(mut p) = self.ports.write() {
            p.insert(server.name().into(), bound.port());
        }
        if let Ok(mut w) = self.wire.write() {
            w.push(server.clone());
        }
        tokio::spawn(async move {
            if let Err(e) = server.serve(listener).await {
                tracing::warn!(server = server.name(), error = %e, "wire server stopped");
            }
        });
        Ok(bound)
    }

    /// The port a listener registered under `name` (`http`, `kafka`, ...).
    pub fn port(&self, name: &str) -> Option<u16> {
        self.ports.read().ok()?.get(name).copied()
    }

    /// The sandbox whose access key is `key`.
    pub fn sandbox_by_access_key(&self, key: &str) -> Option<mcle_sdk::SandboxId> {
        self.sandboxes.by_access_key(key)
    }

    /// The TLS acceptor for the local CA, when TLS is enabled.
    pub fn tls_acceptor(&self) -> Option<tokio_rustls::TlsAcceptor> {
        self.tls.as_ref().map(|(_, a)| a.clone())
    }

    pub async fn serve(self: &Arc<Self>, addr: SocketAddr) -> std::io::Result<RunningGateway> {
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        if let Ok(mut p) = self.ports.write() {
            p.insert("http".into(), addr.port());
        }
        {
            let mut cfg = match self.host.config.write() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            if cfg.public_base_url.ends_with(":0") || cfg.public_base_url.is_empty() {
                let host = cfg
                    .public_base_url
                    .trim_end_matches(":0")
                    .trim_end_matches('/')
                    .to_string();
                let host = if host.is_empty() {
                    "http://localhost".into()
                } else {
                    host
                };
                cfg.public_base_url = format!("{host}:{}", addr.port());
            }
        }
        let held = self
            .held_restore
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(sandboxes) = held {
            self.restored(sandboxes);
        }
        let (tx, mut rx) = watch::channel(false);
        let gw = self.clone();
        let task = tokio::spawn(async move {
            let graceful = GracefulShutdown::new();
            let reaper = gw.clone();
            let reap = tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    for sb in reaper.sandboxes.expire(reaper.host.clock.now()) {
                        reaper.host.state.reset(Some(&sb));
                        reaper.coverage.reset(Some(&sb.0));
                        reaper.requests.reset(Some(&sb.0));
                        reaper.forget_captures(Some(&sb));
                    }
                }
            });
            loop {
                tokio::select! {
                    acc = listener.accept() => {
                        let Ok((stream, peer)) = acc else { continue };
                        let gw = gw.clone();
                        let watcher = graceful.watcher();
                        // Small gRPC frames and trailers otherwise wait out a delayed ACK.
                        let _ = stream.set_nodelay(true);
                        let stream = Resettable::new(stream);
                        tokio::spawn(async move {
                            let reset = stream.flag.clone();
                            let svc = |secure: bool| {
                                let gw = gw.clone();
                                let reset = reset.clone();
                                service_fn(move |req: Request<Incoming>| {
                                    let gw = gw.clone();
                                    let reset = reset.clone();
                                    // HTTP/2 resets one stream; HTTP/1 has only the connection.
                                    let http1 = req.version() < http::Version::HTTP_2;
                                    async move {
                                        let response = gw.handle(req, secure, peer.ip()).await;
                                        if response.extensions().get::<ResetConnection>().is_none() {
                                            return Ok(response);
                                        }
                                        if http1 {
                                            reset.store(true, Ordering::SeqCst);
                                        }
                                        Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
                                    }
                                })
                            };
                            let mut builder = Builder::new(TokioExecutor::new());
                            builder.http2().max_concurrent_streams(MAX_STREAMS);
                            // A TLS ClientHello starts with record type 0x16; anything else is plain HTTP.
                            let mut first = [0u8; 1];
                            let acceptor = gw.tls.as_ref().map(|(_, a)| a.clone());
                            let result = match acceptor {
                                Some(acceptor) if matches!(stream.tcp.peek(&mut first).await, Ok(1) if first[0] == 0x16) => {
                                    match acceptor.accept(stream).await {
                                        Ok(tls) => {
                                            watcher
                                                .watch(builder.serve_connection_with_upgrades(TokioIo::new(tls), svc(true)).into_owned())
                                                .await
                                        }
                                        Err(e) => {
                                            tracing::debug!(error = %e, "TLS handshake failed");
                                            return;
                                        }
                                    }
                                }
                                _ => {
                                    watcher
                                        .watch(builder.serve_connection_with_upgrades(TokioIo::new(stream), svc(false)).into_owned())
                                        .await
                                }
                            };
                            if let Err(e) = result {
                                tracing::debug!(error = %e, "connection closed");
                            }
                        });
                    }
                    _ = rx.changed() => break,
                }
            }
            reap.abort();
            gw.stopping.send_replace(true);
            let drain = async { tokio::join!(graceful.shutdown(), gw.sessions.drained()) };
            let _ = tokio::time::timeout(Duration::from_millis(1500), drain).await;
        });
        if !self.ready_held.load(Ordering::SeqCst) {
            self.ready.store(true, Ordering::SeqCst);
        }
        Ok(RunningGateway {
            addr,
            gateway: self.clone(),
            shutdown: tx,
            task,
        })
    }

    async fn handle(
        self: Arc<Self>,
        req: Request<Incoming>,
        secure: bool,
        peer: std::net::IpAddr,
    ) -> Response<Either<Full<Bytes>, GrpcBody>> {
        let (parts, body) = req.into_parts();
        if crate::grpc::is_grpc(&parts) {
            return crate::grpc::handle(&self, parts, body, secure, peer)
                .await
                .map(Either::Right);
        }
        self.handle_http(parts, body, secure, peer)
            .await
            .map(Either::Left)
    }

    async fn handle_http(
        self: Arc<Self>,
        parts: http::request::Parts,
        body: Incoming,
        secure: bool,
        peer: std::net::IpAddr,
    ) -> Response<Full<Bytes>> {
        let raw = match body.collect().await {
            Ok(b) => b.to_bytes(),
            Err(e) => {
                return crate::internal::plain(400, &format!("failed to read body: {e}"));
            }
        };
        let head = crate::pipeline::head_from_parts(&parts);
        if head.path.starts_with("/_mcle/") || head.path == "/_mcle" {
            return crate::internal::handle(&self, head, raw, secure).await;
        }
        if matches!(head.method.as_str(), "GET" | "HEAD") {
            if let Some(v) = self.config.static_json.get(&head.path) {
                return crate::internal::json_resp(200, v.clone());
            }
        }
        if crate::upgrade::is_websocket(&parts) {
            return crate::upgrade::handle(&self, parts, secure, peer).await;
        }
        crate::pipeline::handle(&self, head, raw, secure, peer).await
    }
}
