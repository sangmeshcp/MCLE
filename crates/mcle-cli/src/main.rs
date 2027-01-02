#![forbid(unsafe_code)]

mod certs;
mod client;
mod compat;
mod daemon;
mod doctor;
mod inspect;
mod parity;
mod persist;
mod provision;
mod record;
mod seed;
mod services;
mod tf;
mod tf_check;
mod tf_deps;

use anyhow::{anyhow, Context, Result};
use clap::{Args, Parser, Subcommand};
use mcle_core::coverage::{render, violations, Strict};
use mcle_core::faults::{FaultKey, FunctionFault};
use mcle_core::CoreOptions;
use mcle_engine_dbserver::DbServers;
use mcle_gateway::{Gateway, GatewayConfig, RunningGateway, TlsSettings};
use mcle_runtime::{Functions, InvokeFault};
use mcle_sdk::host::HostConfig;
use mcle_sdk::{IamMode, SandboxId, WireServer};
use serde_json::{json, Value};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

const EXIT_CONFIG: u8 = 2;
const EXIT_BIND: u8 = 3;
const EXIT_TIMEOUT: u8 = 4;
const EXIT_STRICT: u8 = 10;

#[derive(Parser)]
#[command(
    name = "mcle",
    version,
    about = "Multi-cloud local emulator (AWS, Azure, GCP, OCI, IBM Cloud)"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum LogsCmd {
    /// What a function wrote in its recent calls.
    Fn(inspect::FnLogs),
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the emulator, in the foreground or with `-d` in the background.
    Start {
        #[command(flatten)]
        server: ServerArgs,
        #[command(flatten)]
        daemon: daemon::DaemonArgs,
    },
    /// Stop a background instance.
    Stop {
        #[arg(long, default_value = daemon::DEFAULT_NAME)]
        name: String,
    },
    /// Show whether a background instance is running (exit 0 only if it answers).
    Status {
        #[arg(long, default_value = daemon::DEFAULT_NAME)]
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Print the log of a background instance, or of a function.
    #[command(args_conflicts_with_subcommands = true)]
    Logs {
        #[command(subcommand)]
        of: Option<LogsCmd>,
        #[arg(long, default_value = daemon::DEFAULT_NAME)]
        name: String,
        /// Keep printing until the instance exits.
        #[arg(short, long)]
        follow: bool,
    },
    /// Run a command with the variables of a running instance.
    Exec {
        #[command(flatten)]
        target: daemon::TargetArgs,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List services and the fidelity level of each operation.
    Services {
        /// `cloud` or `cloud/service`, such as `aws/s3`.
        filter: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Check ports, CA trust, proxy settings, clock and tools.
    Doctor,
    /// Show what was sent to a running instance.
    Inspect {
        #[command(subcommand)]
        cmd: inspect::InspectCmd,
    },
    /// Start the emulator, run a command against it, then stop.
    Run {
        #[command(flatten)]
        server: ServerArgs,
        /// Fail with exit code 10 on fidelity gaps: L1 (only L0 calls) or L2 (also L1 data-plane calls).
        #[arg(long, num_args = 0..=1, default_missing_value = "L2", require_equals = true)]
        strict: Option<String>,
        /// Write report.{md,json,xml} and state.json here.
        #[arg(long, env = "MCLE_ARTIFACTS_DIR")]
        artifacts_dir: Option<PathBuf>,
        /// When to write artifacts: always | on-failure.
        #[arg(long, default_value = "always")]
        artifacts: String,
        /// Also give the command the HTTPS proxy and temporary CA that `mcle tf` gives, so
        /// that SDKs and CLIs using their default endpoints reach the emulator.
        #[arg(long)]
        proxy: bool,
        #[arg(trailing_var_arg = true, required = true)]
        command: Vec<String>,
    },
    /// Start the emulator, run terraform against it with plain provider blocks, then stop.
    Tf {
        #[command(flatten)]
        server: ServerArgs,
        /// Fail with exit code 10 on fidelity gaps: L1 (only L0 calls) or L2 (also L1 data-plane calls).
        #[arg(long, num_args = 0..=1, default_missing_value = "L2", require_equals = true)]
        strict: Option<String>,
        /// Write report.{md,json,xml} and state.json here.
        #[arg(long, env = "MCLE_ARTIFACTS_DIR")]
        artifacts_dir: Option<PathBuf>,
        /// When to write artifacts: always | on-failure.
        #[arg(long, default_value = "always")]
        artifacts: String,
        /// Emulator state kept between runs: loaded at start when present, saved at exit.
        #[arg(long, env = "MCLE_TF_STATE", default_value = ".mcle/state.json")]
        state: PathBuf,
        /// Terraform (or OpenTofu) binary.
        #[arg(long, env = "TERRAFORM", default_value = "terraform")]
        terraform: String,
        /// Arguments passed to terraform, e.g. `mcle tf -- apply -auto-approve`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print environment exports for SDKs/CLIs.
    Env {
        #[arg(long, default_value = "all")]
        cloud: String,
        /// Omit the CA trust variables.
        #[arg(long)]
        no_tls: bool,
        #[arg(long, env = "MCLE_CA_DIR")]
        ca_dir: Option<PathBuf>,
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
    },
    /// Wait until a running instance is ready.
    Wait {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        #[arg(long, default_value = "30")]
        timeout: u64,
    },
    /// Exit 0 if a running instance is healthy (for container HEALTHCHECK).
    Healthcheck {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
    },
    /// Print the coverage report of a running instance.
    Report {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        /// md | json | junit
        #[arg(long, default_value = "md")]
        format: String,
        #[arg(long)]
        strict: Option<String>,
    },
    /// Export or import emulator state.
    State {
        #[command(subcommand)]
        cmd: StateCmd,
    },
    /// Inspect or change IAM evaluation on a running instance.
    Iam {
        #[command(subcommand)]
        cmd: IamCmd,
    },
    /// Run a command against your real cloud account and record its calls.
    Record(record::RecordArgs),
    /// Check the emulator against recordings of a real cloud.
    Parity {
        #[command(subcommand)]
        cmd: parity::ParityCmd,
    },
    /// Print the local CA certificate (PEM) that HTTPS on the shared port uses.
    Ca {
        #[command(subcommand)]
        cmd: CaCmd,
    },
}

#[derive(Subcommand)]
enum StateCmd {
    Export {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        #[arg(long)]
        file: PathBuf,
    },
    Import {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        #[arg(long)]
        file: PathBuf,
    },
    /// Save the state of a running instance as a named snapshot.
    Save {
        snapshot: String,
        #[command(flatten)]
        target: daemon::TargetArgs,
    },
    /// Replace the state of a running instance with a named snapshot.
    Load {
        snapshot: String,
        #[command(flatten)]
        target: daemon::TargetArgs,
    },
    /// List named snapshots.
    List,
}

#[derive(Subcommand)]
enum IamCmd {
    /// Show the principal, action, resource and matched policies behind a request's decision.
    Explain {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        #[arg(long)]
        request_id: String,
    },
    /// Switch the IAM mode: off | audit | enforce.
    Mode {
        #[arg(long, env = "MCLE_ENDPOINT", default_value = "http://localhost:4700")]
        url: String,
        mode: String,
    },
}

#[derive(Subcommand)]
enum CaCmd {
    Export {
        #[arg(long, env = "MCLE_CA_DIR")]
        ca_dir: Option<PathBuf>,
        /// Write to this file instead of stdout.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Args, Clone)]
struct ServerArgs {
    #[arg(long, env = "MCLE_BIND", default_value = "127.0.0.1")]
    bind: IpAddr,
    /// 0 picks a free port; see --port-file.
    #[arg(long, env = "MCLE_PORT")]
    port: Option<u16>,
    /// Write `{"http": <port>, "url": ..., "kafka": <port>, "amqp": <port>, ...}` here once
    /// listening.
    #[arg(long, env = "MCLE_PORT_FILE")]
    port_file: Option<PathBuf>,
    /// Host used in generated URLs (e.g. a CI service alias).
    #[arg(long, env = "MCLE_PUBLIC_HOST")]
    public_host: Option<String>,
    /// Comma-separated clouds to enable (default: all compiled in).
    #[arg(long, env = "MCLE_CLOUDS", value_delimiter = ',')]
    clouds: Vec<String>,
    /// off | audit | enforce
    #[arg(long, env = "MCLE_IAM", default_value = "audit")]
    iam: String,
    #[arg(long, env = "MCLE_SEED", default_value = "0")]
    seed: u64,
    /// real | fixed:<rfc3339>
    #[arg(long, env = "MCLE_CLOCK", default_value = "real")]
    clock: String,
    #[arg(long, env = "MCLE_LRO_DELAY_MS", default_value = "0")]
    lro_delay_ms: u64,
    /// How functions run: auto | container | process | mock (default: MCLE_FUNCTIONS, else auto).
    #[arg(long, value_name = "MODE", value_parser = ["auto", "container", "process", "mock"])]
    functions: Option<String>,
    /// Snapshot file to load at startup.
    #[arg(long, env = "MCLE_STATE_IMPORT")]
    state_import: Option<PathBuf>,
    /// JSON/array of fault rules to load at startup.
    #[arg(long, env = "MCLE_FAULTS")]
    faults: Option<PathBuf>,
    /// text | json
    #[arg(long, env = "MCLE_LOG_FORMAT", default_value = "text")]
    log_format: String,
    /// Serve plain HTTP only (no TLS on the shared port).
    #[arg(long, env = "MCLE_NO_TLS")]
    no_tls: bool,
    /// Directory holding the local CA (default: $XDG_DATA_HOME/mcle/ca or ~/.local/share/mcle/ca).
    #[arg(long, env = "MCLE_CA_DIR")]
    ca_dir: Option<PathBuf>,
    /// Kafka protocol port: 9092 for `start`, otherwise (or with `--port 0`) a free port.
    #[arg(long, env = "MCLE_KAFKA_PORT")]
    kafka_port: Option<u16>,
    /// Do not serve the Kafka protocol.
    #[arg(long, env = "MCLE_NO_KAFKA")]
    no_kafka: bool,
    /// AMQP 1.0 port (Event Hubs): 5672 for `start`, otherwise (or with `--port 0`) a free port.
    #[arg(long, env = "MCLE_AMQP_PORT")]
    amqp_port: Option<u16>,
    /// Do not serve AMQP.
    #[arg(long, env = "MCLE_NO_AMQP")]
    no_amqp: bool,
    /// Container registry (OCI distribution) port: 5000 for `start`, otherwise (or with
    /// `--port 0`) a free port.
    #[arg(long, env = "MCLE_REGISTRY_PORT")]
    registry_port: Option<u16>,
    /// Do not serve the container registry.
    #[arg(long, env = "MCLE_NO_REGISTRY")]
    no_registry: bool,
    /// DNS port (UDP and TCP) for zones created through the cloud DNS APIs: 5353 for `start`,
    /// otherwise (or with `--port 0`) a free port.
    #[arg(long, env = "MCLE_DNS_PORT")]
    dns_port: Option<u16>,
    /// Do not serve DNS.
    #[arg(long, env = "MCLE_NO_DNS")]
    no_dns: bool,
    /// Container CLI (`docker`, `podman` or a path) that runs database and cache servers for
    /// managed database instances, and container-image functions. Off by default.
    #[arg(long, env = "MCLE_SIDECARS")]
    sidecars: Option<String>,
    /// Run a real Kubernetes (k3s) for every EKS, AKS, GKE, OKE and IKS cluster. It runs as a
    /// privileged container, so it needs `--sidecars` and is off by default.
    #[arg(long, env = "MCLE_KUBERNETES", value_parser = clap::builder::BoolishValueParser::new())]
    kubernetes: bool,
    /// OTLP/HTTP collector (`http://localhost:4318`) to export ingested logs, metrics and
    /// traces to. Off by default.
    #[arg(long, env = "MCLE_OTLP_ENDPOINT")]
    otlp_endpoint: Option<String>,
    /// Declarative seed file (`mcle.seed.yaml` or `.json`) to apply at startup.
    #[arg(long, env = "MCLE_SEED_FILE")]
    seed_file: Option<PathBuf>,
    /// Directory of startup hooks (`*.state.json`, `*.seed.{yaml,yml,json}`, `*.sh`) run in
    /// sorted order once the server is listening.
    #[arg(long, env = "MCLE_INIT_DIR")]
    init_dir: Option<PathBuf>,
    /// Behave like another emulator: `localstack` serves `/_localstack/health`, and `start`
    /// listens on 4566 unless --port is given.
    #[arg(long, env = "MCLE_COMPAT", value_enum)]
    compat: Option<compat::Compat>,
    #[command(flatten)]
    persist: persist::PersistArgs,
    /// Set by `mcle run --proxy`: the CA is made for this run and its certificates, never its
    /// key, are written here.
    #[arg(skip)]
    temporary_ca: Option<PathBuf>,
}

enum Failure {
    Config(String),
    Bind(String),
}

type Resolver = Arc<dyn Fn(&str) -> Option<SandboxId> + Send + Sync>;

fn resolver(gw: &Arc<Gateway>) -> Resolver {
    let gw = Arc::downgrade(gw);
    Arc::new(move |user: &str| gw.upgrade()?.sandbox_by_access_key(user))
}

/// Binds a wire server on its explicit port, or its standard one when the HTTP port is fixed.
/// A busy standard port is a warning, not a failure.
fn serve_wire(
    a: &ServerArgs,
    gw: &Gateway,
    server: Arc<dyn WireServer>,
    explicit: Option<u16>,
    default_port: u16,
    label: &str,
) -> Result<(), Failure> {
    let port = match explicit {
        Some(p) => p,
        None if default_port == 0 || a.port == Some(0) => 0,
        None => server.default_port(),
    };
    match gw.serve_wire(server, SocketAddr::new(a.bind, port)) {
        Ok(_) => Ok(()),
        Err(e) if explicit.is_none() && port != 0 => {
            eprintln!(
                "mcle: {label} not served, cannot bind {}:{port}: {e}",
                a.bind
            );
            Ok(())
        }
        Err(e) => Err(Failure::Bind(format!(
            "cannot bind {label} {}:{port}: {e}",
            a.bind
        ))),
    }
}

/// Fault rules with `broker_down`, for the Kafka listener.
fn broker_outage(gw: &Arc<Gateway>) -> mcle_wire_kafka::Outage {
    let gw = Arc::downgrade(gw);
    Arc::new(move |api: &str, user: &str| {
        let key = FaultKey {
            cloud: "kafka",
            service: "kafka",
            op: api,
            resource: "",
            principal: user,
        };
        gw.upgrade()
            .is_some_and(|gw| gw.faults().check_broker(key).is_some())
    })
}

fn start_kafka(a: &ServerArgs, gw: &Arc<Gateway>, default_port: u16) -> Result<(), Failure> {
    let mut server = mcle_wire_kafka::KafkaServer::new(gw.host())
        .with_resolver(resolver(gw))
        .with_outage(broker_outage(gw));
    if let Some(t) = gw.tls_acceptor() {
        server = server.with_tls(t);
    }
    if let Some(h) = &a.public_host {
        server = server.with_advertised_host(h.split("://").last().unwrap_or(h).to_string());
    } else if a.bind.is_unspecified() {
        server = server.with_advertised_host("localhost".into());
    }
    serve_wire(a, gw, Arc::new(server), a.kafka_port, default_port, "Kafka")
}

fn start_amqp(a: &ServerArgs, gw: &Arc<Gateway>, default_port: u16) -> Result<(), Failure> {
    let mut server = mcle_wire_amqp::AmqpServer::new(gw.host()).with_resolver(resolver(gw));
    if let Some(t) = gw.tls_acceptor() {
        server = server.with_tls(t);
    }
    serve_wire(a, gw, Arc::new(server), a.amqp_port, default_port, "AMQP")
}

fn start_registry(a: &ServerArgs, gw: &Arc<Gateway>, default_port: u16) -> Result<(), Failure> {
    let mut server =
        mcle_wire_oci_distribution::OciServer::new(gw.host()).with_resolver(resolver(gw));
    if let Some(t) = gw.tls_acceptor() {
        server = server.with_tls(t);
    }
    serve_wire(
        a,
        gw,
        Arc::new(server),
        a.registry_port,
        default_port,
        "the registry",
    )
}

fn start_dns(a: &ServerArgs, gw: &Arc<Gateway>, default_port: u16) -> Result<(), Failure> {
    let server = mcle_wire_dns::DnsServer::new(gw.host());
    serve_wire(a, gw, Arc::new(server), a.dns_port, default_port, "DNS")
}

fn init_logging(format: &str) {
    let filter =
        tracing_subscriber::EnvFilter::try_from_env("MCLE_LOG").unwrap_or_else(|_| "warn".into());
    let b = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr);
    let _ = if format == "json" {
        b.json().try_init()
    } else {
        b.try_init()
    };
}

async fn start_server(a: &ServerArgs, default_port: u16) -> Result<RunningGateway, Failure> {
    let iam =
        IamMode::parse(&a.iam).ok_or_else(|| Failure::Config(format!("bad --iam `{}`", a.iam)))?;
    let port = a.port.unwrap_or(match a.compat {
        Some(c) if default_port != 0 => c.port(),
        _ => default_port,
    });
    let public = match &a.public_host {
        Some(h) if h.contains("://") => format!("{h}:{port}"),
        Some(h) => format!("http://{h}:{port}"),
        None => format!("http://localhost:{port}"),
    };
    let opts = CoreOptions {
        seed: a.seed,
        clock: a.clock.clone(),
        lro_delay_ms: a.lro_delay_ms,
        config: HostConfig {
            public_base_url: public,
            ..HostConfig::default()
        },
    };
    let (host, session) = persist::host(&a.persist, &opts).map_err(Failure::Config)?;
    let sidecars = a.sidecars.clone();
    DbServers::install(
        &host,
        DbServers::from_env(|k| {
            if k == "MCLE_SIDECARS" {
                sidecars.clone()
            } else {
                std::env::var(k).ok()
            }
        }),
    );
    let functions = Functions::from_env(|k| match k {
        "MCLE_SIDECARS" => a.sidecars.clone(),
        "MCLE_FUNCTIONS" if a.functions.is_some() => a.functions.clone(),
        "MCLE_KUBERNETES" => a.kubernetes.then(|| "1".to_string()),
        _ => std::env::var(k).ok(),
    })
    .map_err(Failure::Config)?;
    if a.kubernetes && functions.containers().is_none() {
        return Err(Failure::Config(
            "--kubernetes needs --sidecars <docker|podman> (MCLE_SIDECARS)".into(),
        ));
    }
    Functions::install(&host, functions);
    DbServers::of(&host)
        .reap_orphans()
        .await
        .map_err(|e| Failure::Config(format!("--sidecars: {e}")))?;
    Functions::of(&host)
        .reap_orphans()
        .await
        .map_err(|e| Failure::Config(format!("--sidecars: {e}")))?;
    // Refused here, not on the first model call, so that a mistake is seen at once.
    let ai = mcle_engine_aigateway::Config::from_env().map_err(Failure::Config)?;
    if let Some(url) = ai.url.as_ref().filter(|u| !u.is_loopback()) {
        tracing::warn!("MCLE_AI_URL: prompts are sent to {} without TLS", url.host);
    }
    if let Some(ep) = a.otlp_endpoint.as_deref().filter(|e| !e.is_empty()) {
        mcle_engine_telemetry::otlp::install(ep)
            .map_err(|e| Failure::Config(format!("--otlp-endpoint: {e}")))?;
    }
    let plugins = mcle_bundle::plugins(&host, &a.clouds);
    if plugins.adapters.is_empty() {
        return Err(Failure::Config(format!(
            "no compiled-in cloud matches --clouds {:?}",
            a.clouds
        )));
    }
    let static_json = compat::static_json(a.compat, &plugins);
    let gw = Gateway::new(
        host,
        plugins,
        GatewayConfig {
            iam,
            strict: None,
            static_json,
            seed: a.seed,
            tls: (!a.no_tls).then(|| TlsSettings {
                ca_dir: match &a.temporary_ca {
                    Some(_) => a.ca_dir.clone(),
                    None => a.ca_dir.clone().or_else(mcle_gateway::tls::default_dir),
                },
                extra_hosts: a
                    .public_host
                    .iter()
                    .map(|h| h.split("://").last().unwrap_or(h).to_string())
                    .collect(),
            }),
        },
    );
    let ready = session.attach(&a.persist, &gw).map_err(Failure::Config)?;
    let skip = ready.skip_init();
    if skip && (a.state_import.is_some() || a.seed_file.is_some() || a.init_dir.is_some()) {
        eprintln!(
            "mcle: state restored; skipping --state-import, --seed-file and --init-dir \
             (--init-on-restore runs them)"
        );
    }
    if let Some(p) = a.state_import.as_ref().filter(|_| !skip) {
        let doc: Value = read_json(p).map_err(|e| Failure::Config(e.to_string()))?;
        gw.import_snapshot(doc)
            .map_err(|e| Failure::Config(e.to_string()))?;
    }
    if let Some(p) = &a.faults {
        let doc: Value = read_json(p).map_err(|e| Failure::Config(e.to_string()))?;
        let doc = doc.get("faults").cloned().unwrap_or(doc);
        let rules = serde_json::from_value(doc)
            .map_err(|e| Failure::Config(format!("bad faults file: {e}")))?;
        gw.faults().set(rules);
    }
    gw.hold_ready();
    let running = gw
        .serve(SocketAddr::new(a.bind, port))
        .await
        .map_err(|e| Failure::Bind(format!("cannot bind {}:{port}: {e}", a.bind)))?;
    Functions::of(gw.host()).serving(running.addr, &gw.host().config().public_base_url);
    // `function` fault rules act in the runtime, so triggered invocations fail too.
    let faulted = Arc::downgrade(&gw);
    Functions::of(gw.host()).set_fault_hook(Box::new(move |inv| {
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
    if !a.no_kafka {
        start_kafka(a, &gw, default_port)?;
    }
    if !a.no_amqp {
        start_amqp(a, &gw, default_port)?;
    }
    if !a.no_registry {
        start_registry(a, &gw, default_port)?;
    }
    if !a.no_dns {
        start_dns(a, &gw, default_port)?;
    }
    let owner = uuid::Uuid::new_v4().simple().to_string();
    gw.set_owner_key(owner.clone());
    let hooks = Arc::new(provision::StartupHooks {
        gateway: Arc::downgrade(&gw),
        owner,
        base_url: format!("http://{}", loopback(running.addr)),
        env: env_pairs_in(&gw, a.temporary_ca.as_deref()),
        state_import: a.state_import.clone(),
        seed_file: a.seed_file.clone(),
        init_dir: a.init_dir.clone(),
        running: Default::default(),
    });
    gw.set_provisioner(hooks.clone());
    if let Some(pf) = &a.port_file {
        let doc = ports_doc(&running);
        std::fs::write(pf, doc.to_string())
            .map_err(|e| Failure::Config(format!("port file: {e}")))?;
    }
    if !skip && (a.seed_file.is_some() || a.init_dir.is_some()) {
        if let Some(p) = &a.seed_file {
            if let Err(e) = seed::apply_file(hooks.target(None), p).await {
                stop(running).await;
                return Err(Failure::Config(format!("--seed-file: {e:#}")));
            }
        }
        if let Some(dir) = &a.init_dir {
            let run = seed::run_init_dir(&running.gateway, hooks.target(None), &hooks.env, dir);
            if let Err(e) = run.await {
                stop(running).await;
                return Err(Failure::Config(format!("--init-dir: {e:#}")));
            }
        }
    }
    ready.start();
    running.gateway.mark_ready();
    Ok(running)
}

fn ports_doc(running: &RunningGateway) -> Value {
    let gw = &running.gateway;
    json!({
        "http": running.addr.port(),
        "url": gw.host().config().public_base_url,
        "kafka": gw.port("kafka"),
        "amqp": gw.port("amqp"),
        "registry": gw.port("registry"),
        "dns": gw.port("dns"),
    })
}

fn read_json(p: &PathBuf) -> Result<Value> {
    let text = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parsing {}", p.display()))
}

async fn stop(running: RunningGateway) {
    let servers = DbServers::of(running.gateway.host());
    let functions = Functions::of(running.gateway.host());
    running.shutdown().await;
    persist::flush().await;
    functions.shutdown().await;
    servers.shutdown().await;
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(_) => return std::future::pending().await,
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

fn done(r: Result<()>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn failure_code(f: Failure) -> ExitCode {
    match f {
        Failure::Config(m) => {
            eprintln!("mcle: {m}");
            ExitCode::from(EXIT_CONFIG)
        }
        Failure::Bind(m) => {
            eprintln!("mcle: {m}");
            ExitCode::from(EXIT_BIND)
        }
    }
}

fn env_pairs(gw: &Gateway) -> Vec<(String, String)> {
    env_pairs_in(gw, None)
}

/// `ephemeral` receives the trust bundle when the CA has no directory of its own.
fn env_pairs_in(gw: &Gateway, ephemeral: Option<&std::path::Path>) -> Vec<(String, String)> {
    let base = gw.host().config().public_base_url;
    let mut out = vec![("MCLE_ENDPOINT".to_string(), base.clone())];
    for a in gw.adapters() {
        out.extend(a.env(&base));
    }
    let host = base
        .split("://")
        .last()
        .and_then(|h| h.rsplit_once(':').map(|(h, _)| h))
        .unwrap_or("localhost");
    if let Some(p) = gw.port("kafka") {
        out.push(("MCLE_KAFKA_BOOTSTRAP".to_string(), format!("{host}:{p}")));
    }
    if let Some(p) = gw.port("amqp") {
        out.push((
            "MCLE_AMQP_ENDPOINT".to_string(),
            format!("amqp://{host}:{p}"),
        ));
        let cs = format!(
            "Endpoint=sb://{host}:{p};SharedAccessKeyName=RootManageSharedAccessKey;\
             SharedAccessKey=mcle;UseDevelopmentEmulator=true"
        );
        out.push(("MCLE_EVENTHUB_CONNECTION_STRING".to_string(), cs.clone()));
        out.push(("MCLE_SERVICEBUS_CONNECTION_STRING".to_string(), cs));
    }
    if let Some(p) = gw.port("registry") {
        out.push(("MCLE_REGISTRY".to_string(), format!("{host}:{p}")));
    }
    if let Some(p) = gw.port("dns") {
        out.push(("MCLE_DNS".to_string(), format!("{host}:{p}")));
    }
    if let Some(ca) = gw.ca() {
        out.extend(trust_env(&ca, ephemeral));
    }
    out
}

// Variables that make common TLS stacks trust the local CA while keeping the roots the
// process already trusts (the bundle is the current trust store plus the MCLE CA).
fn trust_env(
    ca: &mcle_gateway::tls::LocalCa,
    ephemeral: Option<&std::path::Path>,
) -> Vec<(String, String)> {
    let dir = ca
        .dir
        .clone()
        .or_else(|| ephemeral.map(PathBuf::from))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("mcle-ca-{}", std::process::id())));
    let bundle = match ca.write_bundle(&dir, mcle_gateway::tls::system_bundle().as_deref()) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("mcle: cannot write CA bundle in {}: {e}", dir.display());
            return Vec::new();
        }
    };
    let (b, c) = (
        bundle.display().to_string(),
        dir.join("ca.pem").display().to_string(),
    );
    vec![
        ("MCLE_CA_CERT".into(), c.clone()),
        ("NODE_EXTRA_CA_CERTS".into(), c),
        ("SSL_CERT_FILE".into(), b.clone()),
        ("REQUESTS_CA_BUNDLE".into(), b.clone()),
        ("CURL_CA_BUNDLE".into(), b.clone()),
        ("AWS_CA_BUNDLE".into(), b),
    ]
}

fn write_artifacts(dir: &PathBuf, gw: &Gateway, strict: Option<Strict>) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let entries = gw.coverage().entries(None);
    std::fs::write(dir.join("report.md"), render(&entries, "md", strict))?;
    std::fs::write(dir.join("report.json"), render(&entries, "json", strict))?;
    std::fs::write(dir.join("report.xml"), render(&entries, "junit", strict))?;
    let snap = gw.export_snapshot()?;
    persist::write_private(&dir.join("state.json"), &serde_json::to_vec_pretty(&snap)?)
}

async fn run_child(
    server: ServerArgs,
    strict: Option<String>,
    artifacts_dir: Option<PathBuf>,
    artifacts: String,
    command: Vec<String>,
    proxy: bool,
    terraform_state: Option<PathBuf>,
) -> ExitCode {
    let strict = match strict.as_deref().map(Strict::parse) {
        None => None,
        Some(Some(s)) => Some(s),
        Some(None) => {
            return failure_code(Failure::Config("bad --strict (expected L1 or L2)".into()))
        }
    };
    let mut server = server;
    // Removed when this function returns, after the command has exited.
    let certificates = if proxy {
        if server.no_tls {
            return failure_code(Failure::Config("--proxy needs TLS: remove --no-tls".into()));
        }
        match certs::CertificateDir::new() {
            Ok(d) => Some(d),
            Err(e) => return failure_code(Failure::Config(format!("--proxy: certificate: {e}"))),
        }
    } else {
        None
    };
    server.temporary_ca = certificates.as_ref().map(|d| d.0.clone());
    let running = match start_server(&server, 0).await {
        Ok(r) => r,
        Err(f) => return failure_code(f),
    };
    let gw = running.gateway.clone();
    let Some((prog, args)) = command.split_first() else {
        return failure_code(Failure::Config("missing command after --".into()));
    };
    let mut env = env_pairs_in(&gw, server.temporary_ca.as_deref());
    if terraform_state.is_some() || proxy {
        match terraform_env(&running, server.temporary_ca.as_deref()).await {
            Ok(extra) => {
                // AWS clients reach their real hostnames, S3 buckets included, through the proxy.
                env.retain(|(k, _)| k != "AWS_ENDPOINT_URL");
                env.extend(extra);
            }
            Err(e) => {
                stop(running).await;
                return failure_code(Failure::Bind(format!("proxy: {e}")));
            }
        }
    }
    if let Some(dir) = &certificates {
        match proxy_trust_env(&gw, &dir.0) {
            Ok(extra) => env.extend(extra),
            Err(e) => {
                stop(running).await;
                return failure_code(Failure::Config(format!("--proxy: certificate: {e}")));
            }
        }
    }
    let mut cmd = tokio::process::Command::new(prog);
    cmd.args(args).envs(env);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            stop(running).await;
            return failure_code(Failure::Config(format!("cannot run `{prog}`: {e}")));
        }
    };
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = shutdown_signal() => {
            let _ = child.start_kill();
            child.wait().await.ok()
        }
    };
    let child_code = status.and_then(|s| s.code()).unwrap_or(1);
    let viol = strict
        .map(|s| violations(&gw.coverage().entries(None), s))
        .unwrap_or_default();
    let failed = child_code != 0 || !viol.is_empty();
    if let Some(dir) = &artifacts_dir {
        if artifacts == "always" || failed {
            if let Err(e) = write_artifacts(dir, &gw, strict) {
                eprintln!("mcle: writing artifacts: {e}");
            }
        }
    }
    if let Some(p) = &terraform_state {
        if let Err(e) = save_state(p, &gw) {
            eprintln!("mcle: saving state to {}: {e}", p.display());
        }
    }
    stop(running).await;
    if !viol.is_empty() {
        eprintln!("mcle: strict mode violations:");
        for v in &viol {
            eprintln!("  - {v}");
        }
        if child_code == 0 {
            return ExitCode::from(EXIT_STRICT);
        }
    }
    ExitCode::from(u8::try_from(child_code).unwrap_or(1))
}

fn save_state(path: &std::path::Path, gw: &Gateway) -> Result<()> {
    let snap = gw.export_snapshot()?;
    persist::write_private(path, &serde_json::to_vec_pretty(&snap)?)
}

async fn run_tf_check(
    mut server: ServerArgs,
    mut strict: Option<String>,
    mut artifacts_dir: Option<PathBuf>,
    mut artifacts: String,
    state: PathBuf,
    mut terraform: String,
    args: Vec<String>,
) -> ExitCode {
    let opts = match tf_check::CheckArgs::try_parse_from(&args) {
        Ok(o) => o,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::from(EXIT_CONFIG)
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    if let Some(iam) = &opts.iam {
        server.iam = iam.clone();
    }
    if let Some(s) = &opts.strict {
        strict = Some(s.clone());
    }
    if let Some(dir) = &opts.artifacts_dir {
        artifacts_dir = Some(dir.clone());
    }
    if let Some(a) = &opts.artifacts {
        artifacts = a.clone();
    }
    if let Some(tf_bin) = &opts.terraform {
        terraform = tf_bin.clone();
    }
    let strict = match strict.as_deref().map(Strict::parse) {
        None => None,
        Some(Some(s)) => Some(s),
        Some(None) => {
            return failure_code(Failure::Config("bad --strict (expected L1 or L2)".into()))
        }
    };
    let running = match start_server(&server, 0).await {
        Ok(r) => r,
        Err(f) => return failure_code(f),
    };
    let gw = running.gateway.clone();
    let mut env = env_pairs(&gw);
    match terraform_env(&running, None).await {
        Ok(extra) => {
            env.retain(|(k, _)| k != "AWS_ENDPOINT_URL");
            env.extend(extra);
        }
        Err(e) => {
            stop(running).await;
            return failure_code(Failure::Bind(format!("terraform proxy: {e}")));
        }
    }
    let mut outcome = tf_check::run_pipeline(&gw, &terraform, &env, &opts).await;
    let viol = strict
        .map(|s| violations(&gw.coverage().entries(None), s))
        .unwrap_or_default();
    if !viol.is_empty() {
        outcome.report.passed = false;
        outcome.report.steps.push(tf_check::StepResult {
            name: "strict".into(),
            passed: false,
            duration_ms: 0,
            message: Some(viol.join("; ")),
        });
    }
    let failed = outcome.exit_code != 0 || !viol.is_empty();
    if let Some(dir) = &artifacts_dir {
        if artifacts == "always" || failed {
            if let Err(e) = write_artifacts(dir, &gw, strict) {
                eprintln!("mcle: writing artifacts: {e}");
            }
            if let Some(plan_bytes) = &outcome.plan_json {
                if let Err(e) = std::fs::write(dir.join("plan.json"), plan_bytes) {
                    eprintln!("mcle: writing plan.json: {e}");
                }
            }
            let findings = gw.iam().findings();
            if let Ok(bytes) = serde_json::to_vec_pretty(&findings) {
                if let Err(e) = std::fs::write(dir.join("iam-audit.json"), bytes) {
                    eprintln!("mcle: writing iam-audit.json: {e}");
                }
            }
            if let Ok(bytes) = serde_json::to_vec_pretty(&outcome.report.to_json()) {
                if let Err(e) = std::fs::write(dir.join("tf-check.json"), bytes) {
                    eprintln!("mcle: writing tf-check.json: {e}");
                }
            }
            if let Err(e) = std::fs::write(
                dir.join("tf-check.xml"),
                tf_check::render_junit("mcle-tf-check", "mcle.tf.check", &outcome.report.steps),
            ) {
                eprintln!("mcle: writing tf-check.xml: {e}");
            }
        }
    }
    if opts.keep {
        if let Err(e) = save_state(&state, &gw) {
            eprintln!("mcle: saving state to {}: {e}", state.display());
        }
    }
    stop(running).await;
    if !viol.is_empty() {
        eprintln!("mcle: strict mode violations:");
        for v in &viol {
            eprintln!("  - {v}");
        }
        if outcome.exit_code == 0 {
            return ExitCode::from(EXIT_STRICT);
        }
    }
    ExitCode::from(u8::try_from(outcome.exit_code).unwrap_or(1))
}

fn loopback(mut addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_unspecified() {
        addr.set_ip(IpAddr::from([127, 0, 0, 1]));
    }
    addr
}

/// The bundle of the roots in use and the CA, and every variable that names it.
fn proxy_trust_env(gw: &Gateway, dir: &std::path::Path) -> std::io::Result<Vec<(String, String)>> {
    let ca = gw
        .ca()
        .ok_or_else(|| std::io::Error::other("no CA to serve TLS with"))?;
    let bundle = ca.write_bundle(dir, mcle_gateway::tls::system_bundle().as_deref())?;
    let mut env: Vec<(String, String)> = certs::certificate_env(&dir.join("ca.pem"), &bundle)
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect();
    env.push((
        "MCLE_CA_CERT".into(),
        dir.join("ca.pem").display().to_string(),
    ));
    // Node reads the proxy variables only when told to.
    env.push(("NODE_USE_ENV_PROXY".into(), "1".into()));
    Ok(env)
}

async fn terraform_env(
    running: &RunningGateway,
    state_dir: Option<&std::path::Path>,
) -> std::io::Result<Vec<(String, String)>> {
    let gw = running.gateway.clone();
    let proxy = tf::listen(gw.clone(), loopback(running.addr), tf::Upstream::from_env()).await?;
    let state_dir = state_dir
        .map(PathBuf::from)
        .or_else(|| gw.ca().and_then(|c| c.dir.clone()))
        .unwrap_or_else(|| std::env::temp_dir().join(format!("mcle-tf-{}", std::process::id())));
    let url = format!("http://{proxy}");
    let mut env = vec![
        ("HTTPS_PROXY".to_string(), url.clone()),
        ("https_proxy".to_string(), url),
        ("NO_PROXY".to_string(), "127.0.0.1,localhost".to_string()),
        ("no_proxy".to_string(), "127.0.0.1,localhost".to_string()),
        ("CHECKPOINT_DISABLE".to_string(), "1".to_string()),
    ];
    env.extend(tf::provider_env(&gw, &state_dir));
    Ok(env)
}

async fn wait_ready(url: &str, timeout: u64) -> ExitCode {
    let deadline = Instant::now() + Duration::from_secs(timeout);
    loop {
        if let Ok((200, _)) = client::get(&format!("{url}/_mcle/ready")).await {
            return ExitCode::SUCCESS;
        }
        if Instant::now() >= deadline {
            eprintln!("mcle: {url} not ready after {timeout}s");
            return ExitCode::from(EXIT_TIMEOUT);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn remote(result: Result<String>) -> ExitCode {
    match result {
        Ok(s) => {
            println!("{}", s.trim_end());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mcle: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn ok_body(r: Result<(u16, String)>) -> Result<String> {
    match r? {
        (200..=299, b) => Ok(b),
        (s, b) => Err(anyhow!("HTTP {s}: {b}")),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Start { server, daemon } if daemon.detach && daemon.daemon_id.is_none() => {
            init_logging(&server.log_format);
            daemon::start(&daemon.name, daemon.wait_timeout)
        }
        Cmd::Start { server: a, daemon } => {
            init_logging(&a.log_format);
            let running = match start_server(&a, 4700).await {
                Ok(r) => r,
                Err(f) => return failure_code(f),
            };
            eprintln!(
                "mcle: listening on http://{} ({} clouds)",
                running.addr,
                running.gateway.adapters().len()
            );
            if daemon.daemon_id.is_some() {
                let mut ports = ports_doc(&running);
                ports["local"] = json!(format!("http://{}", loopback(running.addr)));
                let env = env_pairs_in(&running.gateway, a.temporary_ca.as_deref());
                if let Err(e) = daemon::publish(&daemon.name, &ports, &env) {
                    stop(running).await;
                    return failure_code(Failure::Config(format!("{e:#}")));
                }
            }
            shutdown_signal().await;
            stop(running).await;
            if let Some(id) = &daemon.daemon_id {
                daemon::withdraw(&daemon.name, id);
            }
            ExitCode::SUCCESS
        }
        Cmd::Stop { name } => daemon::stop(&name),
        Cmd::Status { name, json } => daemon::status(&name, json).await,
        Cmd::Logs {
            of: Some(LogsCmd::Fn(args)),
            ..
        } => inspect::fn_logs(args).await,
        Cmd::Logs {
            of: None,
            name,
            follow,
        } => daemon::logs(&name, follow),
        Cmd::Exec { target, command } => daemon::exec(&target, &command).await,
        Cmd::Services { filter, json } => services::run(filter.as_deref(), json),
        Cmd::Doctor => doctor::run().await,
        Cmd::Inspect { cmd } => inspect::run(cmd).await,
        Cmd::Record(args) => record::run(args).await,
        Cmd::Parity { cmd } => parity::run(cmd).await,
        Cmd::Run {
            server,
            strict,
            artifacts_dir,
            artifacts,
            proxy,
            command,
        } => {
            init_logging(&server.log_format);
            run_child(
                server,
                strict,
                artifacts_dir,
                artifacts,
                command,
                proxy,
                None,
            )
            .await
        }
        Cmd::Tf {
            server,
            strict,
            artifacts_dir,
            artifacts,
            state,
            terraform,
            args,
        } => {
            init_logging(&server.log_format);
            if args.first().map(String::as_str) == Some("check") {
                return run_tf_check(
                    server,
                    strict,
                    artifacts_dir,
                    artifacts,
                    state,
                    terraform,
                    args,
                )
                .await;
            }
            if args.first().map(String::as_str) == Some("deps") {
                let opts = match tf_deps::DepsArgs::try_parse_from(&args) {
                    Ok(o) => o,
                    Err(e) => {
                        let _ = e.print();
                        let code = if e.use_stderr() { EXIT_CONFIG } else { 0 };
                        return ExitCode::from(code);
                    }
                };
                let mut opts = opts;
                opts.artifacts_dir = opts.artifacts_dir.or(artifacts_dir);
                let terraform = opts.terraform.clone().unwrap_or(terraform);
                return match tf_deps::run(&opts, &terraform) {
                    Ok(code) => ExitCode::from(code),
                    Err(e) => failure_code(Failure::Config(e)),
                };
            }
            let mut server = server;
            if server.state_import.is_none() && state.exists() {
                server.state_import = Some(state.clone());
            }
            let command = std::iter::once(terraform).chain(args).collect();
            run_child(
                server,
                strict,
                artifacts_dir,
                artifacts,
                command,
                false,
                Some(state),
            )
            .await
        }
        Cmd::Env {
            cloud,
            url,
            no_tls,
            ca_dir,
        } => {
            let host = match mcle_core::build_host(&CoreOptions {
                config: HostConfig {
                    public_base_url: url.clone(),
                    ..HostConfig::default()
                },
                ..Default::default()
            }) {
                Ok(h) => h,
                Err(e) => return failure_code(Failure::Config(e)),
            };
            let clouds = if cloud == "all" { vec![] } else { vec![cloud] };
            let plugins = mcle_bundle::plugins(&host, &clouds);
            println!("export MCLE_ENDPOINT={url}");
            for a in plugins.adapters {
                for (k, v) in a.env(&url) {
                    println!("export {k}={v}");
                }
            }
            if !no_tls {
                let dir = ca_dir.or_else(mcle_gateway::tls::default_dir);
                match mcle_gateway::tls::LocalCa::load_or_create(dir.as_deref()) {
                    Ok(ca) => trust_env(&ca, None)
                        .into_iter()
                        .for_each(|(k, v)| println!("export {k}={v}")),
                    Err(e) => eprintln!("mcle: CA unavailable: {e}"),
                }
            }
            ExitCode::SUCCESS
        }
        Cmd::Wait { url, timeout } => wait_ready(&url, timeout).await,
        Cmd::Healthcheck { url } => match client::get(&format!("{url}/_mcle/health")).await {
            Ok((200, _)) => ExitCode::SUCCESS,
            _ => ExitCode::FAILURE,
        },
        Cmd::Report {
            url,
            format,
            strict,
        } => {
            let mut u = format!("{url}/_mcle/report?format={format}");
            if let Some(s) = strict {
                u.push_str(&format!("&strict={s}"));
            }
            remote(ok_body(client::get(&u).await).await).await
        }
        Cmd::State {
            cmd: StateCmd::Export { url, file },
        } => {
            let r = ok_body(client::get(&format!("{url}/_mcle/state/export")).await).await;
            match r.and_then(|b| persist::write_private(&file, b.as_bytes())) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("mcle: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        Cmd::State {
            cmd: StateCmd::Save { snapshot, target },
        } => done(persist::save_named(&snapshot, &target).await),
        Cmd::State {
            cmd: StateCmd::Load { snapshot, target },
        } => done(persist::load_named(&snapshot, &target).await),
        Cmd::State {
            cmd: StateCmd::List,
        } => done(persist::list_named()),
        Cmd::Iam {
            cmd: IamCmd::Explain { url, request_id },
        } => {
            let u = format!("{url}/_mcle/iam/explain?request_id={request_id}");
            remote(ok_body(client::get(&u).await).await).await
        }
        Cmd::Iam {
            cmd: IamCmd::Mode { url, mode },
        } => {
            let body = serde_json::json!({ "mode": mode }).to_string().into_bytes();
            remote(ok_body(client::post(&format!("{url}/_mcle/iam/mode"), body).await).await).await
        }
        Cmd::Ca {
            cmd: CaCmd::Export { ca_dir, out },
        } => {
            let dir = ca_dir.or_else(mcle_gateway::tls::default_dir);
            match mcle_gateway::tls::LocalCa::load_or_create(dir.as_deref()) {
                Ok(ca) => match out {
                    Some(p) => match std::fs::write(&p, &ca.cert_pem) {
                        Ok(()) => ExitCode::SUCCESS,
                        Err(e) => failure_code(Failure::Config(format!("{}: {e}", p.display()))),
                    },
                    None => {
                        use std::io::Write;
                        match std::io::stdout().write_all(ca.cert_pem.as_bytes()) {
                            Ok(()) => ExitCode::SUCCESS,
                            Err(e) => failure_code(Failure::Config(format!("stdout: {e}"))),
                        }
                    }
                },
                Err(e) => failure_code(Failure::Config(e)),
            }
        }
        Cmd::State {
            cmd: StateCmd::Import { url, file },
        } => {
            let body = match std::fs::read(&file) {
                Ok(b) => b,
                Err(e) => return failure_code(Failure::Config(format!("{}: {e}", file.display()))),
            };
            remote(ok_body(client::post(&format!("{url}/_mcle/state/import"), body).await).await)
                .await
        }
    }
}
