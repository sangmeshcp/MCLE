//! `mcle record`: the calls a command makes to a real cloud, written as a recording
//! (RFC 0019). The proxy passes their bytes on unchanged and never holds credentials of its
//! own.

use crate::tf::{read_head, Upstream};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;
use clap::Args;
use mcle_gateway::tls::{self, LocalCa};
use mcle_parity::message::{self, Exchange, Parsed};
use mcle_parity::{model, redact};
use std::collections::{BTreeSet, VecDeque};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore, ServerConfig};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const MAX_CALLS: usize = 10_000;
const NOT_PROXIED: &str = "localhost,127.0.0.1,::1,169.254.169.254,metadata.google.internal";

#[derive(Args)]
pub struct RecordArgs {
    /// aws, azure, gcp, oci or ibm.
    #[arg(long)]
    cloud: String,
    /// The recording to write.
    #[arg(long)]
    out: PathBuf,
    /// Run without a terminal: the command may create resources and cost money.
    #[arg(long)]
    yes: bool,
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

#[derive(Default)]
struct Captured {
    /// By the order the requests were made in.
    calls: Vec<(u64, Exchange)>,
    next: u64,
    lost: u32,
    hosts: BTreeSet<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Proxy {
    cloud: String,
    /// The `Proxy-Authorization` value of this run.
    password: String,
    upstream: Option<Upstream>,
    client_side: TlsAcceptor,
    cloud_side: TlsConnector,
    captured: Mutex<Captured>,
    started: Instant,
}

/// The roots the cloud is verified against: `SSL_CERT_FILE` or the system's.
fn roots() -> Result<(PathBuf, RootCertStore)> {
    let path = match std::env::var_os("SSL_CERT_FILE").filter(|f| !f.is_empty()) {
        Some(f) => PathBuf::from(f),
        None => tls::system_bundle()
            .context("no certificate file: set SSL_CERT_FILE to the trusted roots")?,
    };
    let mut store = RootCertStore::empty();
    let certificates = CertificateDer::pem_file_iter(&path)
        .map_err(|e| anyhow!("reading {}: {e}", path.display()))?;
    store.add_parsable_certificates(certificates.filter_map(Result::ok));
    if store.is_empty() {
        bail!("{} holds no certificate", path.display());
    }
    Ok((path, store))
}

fn tls_configs(ca: &Arc<LocalCa>, roots: RootCertStore) -> Result<(TlsAcceptor, TlsConnector)> {
    let http1 = vec![b"http/1.1".to_vec()];
    let mut server: ServerConfig =
        (*tls::server_config(ca.clone(), Vec::new()).map_err(|e| anyhow!(e))?).clone();
    server.alpn_protocols.clone_from(&http1);
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut client = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = http1;
    Ok((
        TlsAcceptor::from(Arc::new(server)),
        TlsConnector::from(Arc::new(client)),
    ))
}

impl Proxy {
    async fn connect(&self, host: &str, target: &str) -> std::io::Result<TcpStream> {
        match &self.upstream {
            Some(up) if !up.bypass(host) => up.connect(target).await,
            _ => TcpStream::connect(target).await,
        }
    }

    async fn serve(&self, mut conn: TcpStream) -> std::io::Result<()> {
        let head = read_head(&mut conn).await?;
        let text = String::from_utf8_lossy(&head);
        let target = match text.split_whitespace().collect::<Vec<_>>()[..] {
            ["CONNECT", target, ..] => target.to_string(),
            _ => {
                return conn
                    .write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n")
                    .await
            }
        };
        let allowed = text.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("proxy-authorization") && value.trim() == self.password
            })
        });
        if !allowed {
            return conn
                .write_all(
                    b"HTTP/1.1 407 Proxy Authentication Required\r\n\
                      Proxy-Authenticate: Basic realm=\"mcle record\"\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
        let (host, port) = target.rsplit_once(':').unwrap_or((&target, "443"));
        let host = host.trim_matches(['[', ']']).to_ascii_lowercase();
        let recorded = port == "443" && model::for_host(&self.cloud, &host).is_some();
        let remote = match self.connect(&host, &target).await {
            Ok(s) => s,
            Err(e) => return refuse(&mut conn, &host, e).await,
        };
        const OPEN: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
        if !recorded {
            if lock(&self.captured).hosts.insert(host.clone()) {
                eprintln!("mcle: {host} is passed through, not recorded");
            }
            let mut remote = remote;
            conn.write_all(OPEN).await?;
            tokio::io::copy_bidirectional(&mut conn, &mut remote).await?;
            return Ok(());
        }
        // The cloud is verified before the client is told the tunnel is open.
        let name = ServerName::try_from(host.clone()).map_err(std::io::Error::other)?;
        let remote = match self.cloud_side.connect(name, remote).await {
            Ok(s) => s,
            Err(e) => return refuse(&mut conn, &host, e).await,
        };
        if lock(&self.captured).hosts.insert(host.clone()) {
            eprintln!("mcle: recording {host}");
        }
        conn.write_all(OPEN).await?;
        let client = self.client_side.accept(conn).await?;
        self.relay(&host, client, remote).await;
        Ok(())
    }

    /// Passes bytes both ways unchanged, reading a copy of them.
    async fn relay<C, S>(&self, host: &str, client: C, server: S)
    where
        C: AsyncRead + AsyncWrite,
        S: AsyncRead + AsyncWrite,
    {
        let (mut from_client, mut to_client) = tokio::io::split(client);
        let (mut from_server, mut to_server) = tokio::io::split(server);
        let stream = Mutex::new(Stream::default());
        let up = async {
            let mut chunk = vec![0; 16 * 1024];
            while let Ok(n @ 1..) = from_client.read(&mut chunk).await {
                // Read before it is sent, so that no answer arrives unasked.
                self.sent(host, &mut lock(&stream), &chunk[..n]);
                if to_server.write_all(&chunk[..n]).await.is_err()
                    || to_server.flush().await.is_err()
                {
                    break;
                }
            }
            to_server.shutdown().await.ok();
        };
        let down = async {
            let mut chunk = vec![0; 16 * 1024];
            loop {
                let n = from_server.read(&mut chunk).await.unwrap_or(0);
                self.received(&mut lock(&stream), &chunk[..n], n == 0);
                if n == 0
                    || to_client.write_all(&chunk[..n]).await.is_err()
                    || to_client.flush().await.is_err()
                {
                    break;
                }
            }
            to_client.shutdown().await.ok();
        };
        tokio::join!(up, down);
    }

    fn give_up(&self, stream: &mut Stream) {
        stream.lost = true;
        stream.requests = Vec::new();
        stream.responses = Vec::new();
        stream.waiting.clear();
        lock(&self.captured).lost += 1;
    }

    fn sent(&self, host: &str, stream: &mut Stream, bytes: &[u8]) {
        if stream.lost {
            return;
        }
        stream.requests.extend_from_slice(bytes);
        loop {
            match message::request(&stream.requests) {
                Ok((request, used)) => {
                    stream.requests.drain(..used);
                    let mut captured = lock(&self.captured);
                    captured.next += 1;
                    let call = Exchange {
                        host: host.to_string(),
                        at_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(0),
                        request,
                        ..Exchange::default()
                    };
                    stream.waiting.push_back((captured.next, call));
                }
                Err(Parsed::Partial) if stream.requests.len() <= 2 * message::MAX_BODY => return,
                Err(_) => return self.give_up(stream),
            }
        }
    }

    fn received(&self, stream: &mut Stream, bytes: &[u8], closed: bool) {
        if stream.lost {
            return;
        }
        stream.responses.extend_from_slice(bytes);
        loop {
            if stream.responses.is_empty() {
                return;
            }
            let method = stream
                .waiting
                .front()
                .map_or("", |(_, c)| c.request.method.as_str());
            match message::response(&stream.responses, method, closed) {
                Ok((response, used)) => {
                    stream.responses.drain(..used);
                    if response.status < 200 {
                        continue;
                    }
                    // An answer to a request not yet read whole cannot be matched.
                    let Some((order, mut call)) = stream.waiting.pop_front() else {
                        return self.give_up(stream);
                    };
                    call.response = response;
                    // A challenge asks the client to sign in; it is not the call's outcome.
                    if call.response.status == 401
                        && call.response.header("www-authenticate").is_some()
                    {
                        continue;
                    }
                    let mut captured = lock(&self.captured);
                    if captured.calls.len() < MAX_CALLS {
                        captured.calls.push((order, call));
                    } else {
                        captured.lost += 1;
                    }
                }
                Err(Parsed::Partial) if stream.responses.len() <= 2 * message::MAX_BODY => return,
                Err(_) => return self.give_up(stream),
            }
        }
    }
}

#[derive(Default)]
struct Stream {
    requests: Vec<u8>,
    responses: Vec<u8>,
    waiting: VecDeque<(u64, Exchange)>,
    lost: bool,
}

async fn refuse(conn: &mut TcpStream, host: &str, error: std::io::Error) -> std::io::Result<()> {
    eprintln!("mcle: cannot reach {host}: {error}");
    conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
        .await
}

/// A directory of our own for the CA certificate. The key stays in memory.
struct CertificateDir(PathBuf);

impl CertificateDir {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("mcle-record-{}", uuid::Uuid::new_v4()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for CertificateDir {
    fn drop(&mut self) {
        for file in ["bundle.pem", "ca.pem"] {
            std::fs::remove_file(self.0.join(file)).ok();
        }
        std::fs::remove_dir(&self.0).ok();
    }
}

fn child_env(proxy: &str, ca: &Path, bundle: &Path) -> Vec<(&'static str, String)> {
    let bundle = bundle.display().to_string();
    let mut env = vec![("NODE_EXTRA_CA_CERTS", ca.display().to_string())];
    env.extend(
        [
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "AWS_CA_BUNDLE",
            "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
            "CLOUDSDK_CORE_CUSTOM_CA_CERTS_FILE",
        ]
        .map(|name| (name, bundle.clone())),
    );
    env.extend(["HTTPS_PROXY", "https_proxy"].map(|name| (name, proxy.to_string())));
    env.extend(["NO_PROXY", "no_proxy"].map(|name| (name, NOT_PROXIED.to_string())));
    env
}

async fn record(args: RecordArgs) -> Result<ExitCode> {
    let hosts: Vec<&str> = model::all()
        .map_err(|e| anyhow!(e))?
        .iter()
        .filter(|m| m.cloud == args.cloud)
        .flat_map(|m| m.hosts.iter().map(String::as_str))
        .collect();
    if hosts.is_empty() {
        bail!("--cloud is one of aws, azure, gcp, oci, ibm");
    }
    let (roots_file, roots) = roots()?;
    eprintln!(
        "mcle: record runs the command against your real {} account: it can create resources \
         and cost money.\nmcle: recorded hosts: {}",
        args.cloud,
        hosts.join(", ")
    );
    if !args.yes && !std::io::stdin().is_terminal() {
        bail!("not run from a terminal: pass --yes to go ahead");
    }
    let ca = Arc::new(LocalCa::load_or_create(None).map_err(|e| anyhow!(e))?);
    let (client_side, cloud_side) = tls_configs(&ca, roots)?;
    let directory = CertificateDir::new().context("creating a directory for the CA")?;
    let bundle = ca
        .write_bundle(&directory.0, Some(&roots_file))
        .context("writing the CA certificate")?;

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let secret = uuid::Uuid::new_v4().simple().to_string();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("mcle:{secret}"));
    let proxy = Arc::new(Proxy {
        cloud: args.cloud.clone(),
        password: format!("Basic {basic}"),
        upstream: Upstream::from_env(),
        client_side,
        cloud_side,
        captured: Mutex::default(),
        started: Instant::now(),
    });
    let recorded = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)?
        .format(&time::format_description::well_known::Rfc3339)?;
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let accepting = {
        let proxy = proxy.clone();
        tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let Ok((conn, _)) = accepted else { break };
                        let proxy = proxy.clone();
                        connections.spawn(async move {
                            if let Err(e) = proxy.serve(conn).await {
                                tracing::debug!("record proxy: {e}");
                            }
                        });
                    }
                    _ = stopped.changed() => break,
                }
            }
            // Answers still on their way get a moment.
            let all = async { while connections.join_next().await.is_some() {} };
            tokio::time::timeout(Duration::from_secs(2), all).await.ok();
        })
    };

    let (program, rest) = args.command.split_first().context("missing command")?;
    let url = format!("http://mcle:{secret}@{address}");
    let mut command = tokio::process::Command::new(program);
    command
        .args(rest)
        .envs(child_env(&url, &directory.0.join("ca.pem"), &bundle))
        .env_remove("ALL_PROXY")
        .env_remove("all_proxy");
    let mut child = command
        .spawn()
        .with_context(|| format!("cannot run `{program}`"))?;
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = crate::shutdown_signal() => {
            child.start_kill().ok();
            child.wait().await.ok()
        }
    };
    stop.send(true).ok();
    accepting.await.ok();

    let (exchanges, lost) = {
        let mut captured = lock(&proxy.captured);
        captured.calls.sort_by_key(|(order, _)| *order);
        let calls = std::mem::take(&mut captured.calls);
        (
            calls.into_iter().map(|(_, c)| c).collect::<Vec<_>>(),
            captured.lost,
        )
    };
    let recording = redact::record(&args.cloud, &recorded, &exchanges);
    if lost + recording.skipped > 0 {
        eprintln!(
            "mcle: {} calls are left out: no model describes them, or they were too large",
            lost + recording.skipped
        );
    }
    let code = status.and_then(|s| s.code()).unwrap_or(1);
    if recording.fixture.entries.is_empty() {
        eprintln!(
            "mcle: nothing to record; {} is not written",
            args.out.display()
        );
        return Ok(ExitCode::from(u8::try_from(code.max(1)).unwrap_or(1)));
    }
    recording
        .fixture
        .write(&args.out, &recording.taint)
        .map_err(|e| anyhow!(e))?;
    eprintln!(
        "mcle: wrote {} calls to {}; read it before you commit it",
        recording.fixture.entries.len(),
        args.out.display()
    );
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

pub async fn run(args: RecordArgs) -> ExitCode {
    match record(args).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::from(crate::EXIT_CONFIG)
        }
    }
}
