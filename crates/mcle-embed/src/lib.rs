//! Runs the MCLE emulator inside a test process, as a dev-dependency.
//!
//! ```no_run
//! use mcle_embed::{Level, Mcle};
//!
//! # async fn test() -> Result<(), mcle_embed::Error> {
//! let mcle = Mcle::start()?;
//! // Point the code under test at mcle.url(), then:
//! mcle.assert_no_gaps(Level::L2);
//! # Ok(())
//! # }
//! ```
//!
//! # Several instances in one process
//!
//! Each [`Mcle`] has its own resources, sandboxes, recorded calls, fault rules, clock, function
//! invocation history, warm function workers and `MCLE_SIDECARS` containers, so tests can run
//! in parallel. Settings read from the environment (`MCLE_FUNCTIONS`, `MCLE_SIDECARS`,
//! `MCLE_OIDC_JWKS`) apply to all of them. Dropping an instance stops its workers and removes
//! its containers.

#![forbid(unsafe_code)]

mod client;

pub use client::{Client, Gap};
pub use mcle_core::coverage::Strict as Level;
pub use mcle_core::faults::{FaultError, FaultRule};
pub use mcle_sdk::IamMode;

use mcle_core::faults::{FaultKey, FunctionFault};
use mcle_core::CoreOptions;
use mcle_engine_dbserver::DbServers;
use mcle_gateway::{Gateway, GatewayConfig, TlsSettings};
use mcle_runtime::{Functions, InvokeFault};
use mcle_sdk::host::HostConfig;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::Deref;
use std::sync::Arc;
use std::thread::JoinHandle;
use tokio::sync::oneshot;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot start MCLE: {0}")]
    Start(String),
    #[error("{0}")]
    Request(String),
    /// Only a fixed clock can be moved.
    #[error("the real clock cannot be advanced: use Builder::clock(\"fixed:<RFC 3339 time>\")")]
    RealClock,
}

/// Settings of an embedded instance; the defaults are those of `mcle start`.
#[derive(Clone, Debug)]
pub struct Builder {
    clouds: Vec<String>,
    iam: IamMode,
    seed: u64,
    clock: String,
    lro_delay_ms: u64,
}

impl Default for Builder {
    fn default() -> Self {
        Builder {
            clouds: Vec::new(),
            iam: IamMode::Audit,
            seed: 0,
            clock: "real".into(),
            lro_delay_ms: 0,
        }
    }
}

impl Builder {
    /// Enables only these clouds (`aws`, `azure`, `gcp`, `oci`, `ibm`).
    pub fn clouds<I: IntoIterator<Item = S>, S: Into<String>>(mut self, clouds: I) -> Self {
        self.clouds = clouds.into_iter().map(Into::into).collect();
        self
    }

    pub fn iam(mut self, mode: IamMode) -> Self {
        self.iam = mode;
        self
    }

    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// `real` or `fixed:<RFC 3339 time>`.
    pub fn clock(mut self, clock: impl Into<String>) -> Self {
        self.clock = clock.into();
        self
    }

    pub fn lro_delay_ms(mut self, ms: u64) -> Self {
        self.lro_delay_ms = ms;
        self
    }

    /// Serves HTTP and HTTPS on a free loopback port, on a thread of its own so that code
    /// under test may block the caller's runtime. Wire protocols (Kafka, AMQP, registry,
    /// DNS) are not served.
    pub fn start(self) -> Result<Mcle, Error> {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("mcle-embed".into())
            .spawn(move || serve(self, ready_tx, stop_rx))
            .map_err(|e| Error::Start(e.to_string()))?;
        let (addr, gateway) = ready_rx
            .recv()
            .map_err(|_| Error::Start("the server thread stopped".into()))?
            .map_err(Error::Start)?;
        Ok(Mcle {
            client: Client::new(format!("http://{addr}"), gateway),
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }
}

type Ready = std::sync::mpsc::Sender<Result<(SocketAddr, Arc<Gateway>), String>>;

fn serve(cfg: Builder, ready: Ready, stop: oneshot::Receiver<()>) {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    runtime.block_on(async {
        match listen(cfg).await {
            Ok(running) => {
                let _ = ready.send(Ok((running.addr, running.gateway.clone())));
                let _ = stop.await;
                let gateway = running.gateway.clone();
                running.shutdown().await;
                // A sandbox client can outlive the instance and keep its host.
                Functions::of(gateway.host()).shutdown().await;
                DbServers::of(gateway.host()).shutdown().await;
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        }
    });
}

async fn listen(cfg: Builder) -> Result<mcle_gateway::RunningGateway, String> {
    let host = mcle_core::build_host(&CoreOptions {
        seed: cfg.seed,
        clock: cfg.clock,
        lro_delay_ms: cfg.lro_delay_ms,
        config: HostConfig {
            public_base_url: "http://127.0.0.1:0".into(),
            ..HostConfig::default()
        },
    })?;
    let plugins = mcle_bundle::plugins(&host, &cfg.clouds);
    if plugins.adapters.is_empty() {
        return Err(format!("no compiled-in cloud matches {:?}", cfg.clouds));
    }
    let gateway = Gateway::new(
        host,
        plugins,
        GatewayConfig {
            iam: cfg.iam,
            strict: None,
            seed: cfg.seed,
            // An in-memory CA: nothing is written to disk.
            tls: Some(TlsSettings::default()),
            ..GatewayConfig::default()
        },
    );
    let running = gateway
        .serve(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .map_err(|e| e.to_string())?;
    // Containers of an instance whose process was killed before it could remove them.
    let sidecars = |e| format!("MCLE_SIDECARS: {e}");
    DbServers::of(running.gateway.host())
        .reap_orphans()
        .await
        .map_err(sidecars)?;
    Functions::of(running.gateway.host())
        .reap_orphans()
        .await
        .map_err(sidecars)?;
    Functions::of(running.gateway.host()).serving(
        running.addr,
        &running.gateway.host().config().public_base_url,
    );
    // `function` fault rules act in the runtime, so triggered invocations fail too.
    let faulted = Arc::downgrade(&running.gateway);
    Functions::of(running.gateway.host()).set_fault_hook(Box::new(move |inv| {
        let key = FaultKey {
            cloud: "",
            service: "",
            op: "Invoke",
            resource: &inv.arn,
            principal: "",
        };
        let rule = faulted.upgrade()?.faults().check_function(key)?;
        let fault = match rule.function? {
            FunctionFault::Timeout => InvokeFault::Timeout,
            FunctionFault::Throttle => InvokeFault::Throttle,
        };
        Some((fault, std::time::Duration::from_millis(rule.latency_ms)))
    }));
    Ok(running)
}

/// A running emulator, stopped when dropped. It is also the [`Client`] for the whole instance.
pub struct Mcle {
    client: Client,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Mcle {
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// Starts an instance with the default settings.
    pub fn start() -> Result<Mcle, Error> {
        Builder::default().start()
    }
}

impl Deref for Mcle {
    type Target = Client;

    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Drop for Mcle {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn dropping_an_instance_frees_its_function_host_and_servers() {
        let mcle = Mcle::start().unwrap();
        let functions = Arc::downgrade(&Functions::of(mcle.gateway().host()));
        let servers = Arc::downgrade(&DbServers::of(mcle.gateway().host()));
        drop(mcle);
        assert_eq!((functions.strong_count(), servers.strong_count()), (0, 0));
    }
}
