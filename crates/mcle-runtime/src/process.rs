//! Warm workers driven over the Lambda Runtime API: pooling, timeouts, error documents and log
//! capture. A [`Launcher`] starts the code; [`ProcessLauncher`] runs it under host interpreters.

use bytes::Bytes;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch, Notify};

/// A stream the runtime's output is read from.
pub(crate) type Output = Box<dyn tokio::io::AsyncRead + Unpin + Send>;

/// The running code of one worker.
#[async_trait::async_trait]
pub(crate) trait Child: Send {
    /// The exit status, once the code has gone.
    async fn wait(&mut self) -> i32;
    async fn kill(&mut self);
}

/// How invocations reach the code.
pub(crate) enum Transport {
    /// The code polls the Runtime API here; connections from other peers are dropped.
    RuntimeApi {
        api: TcpListener,
        peer: Option<IpAddr>,
    },
    /// The code serves Fn's HTTP-over-Unix-socket contract in this directory.
    #[cfg(unix)]
    Fn { dir: PathBuf },
}

pub(crate) struct Launched {
    pub transport: Transport,
    /// How long the code has to report that it is ready, which no invocation is charged for.
    pub start_timeout: Option<Duration>,
    pub output: Vec<Output>,
    pub child: Box<dyn Child>,
}

#[async_trait::async_trait]
pub(crate) trait Launcher: Send + Sync {
    /// Starts user code that polls the Runtime API.
    async fn launch(&self, inv: &Invocation) -> Result<Launched, FnError>;
    /// How long output may trail a response.
    fn log_delay(&self) -> Duration {
        Duration::from_millis(15)
    }
}

pub(crate) struct ProcessLauncher<'a>(pub &'a ProcessRuntime);

struct Process(tokio::process::Child);

#[async_trait::async_trait]
impl Child for Process {
    async fn wait(&mut self) -> i32 {
        let status = self.0.wait().await;
        status.ok().and_then(|s| s.code()).unwrap_or(-1)
    }
    async fn kill(&mut self) {
        let _ = self.0.kill().await;
    }
}

#[async_trait::async_trait]
impl Launcher for ProcessLauncher<'_> {
    async fn launch(&self, inv: &Invocation) -> Result<Launched, FnError> {
        let dir = self.0.code_dir(inv).map_err(|e| {
            FnError::new(
                "InvalidZipFileException",
                format!("Could not unzip uploaded file: {e}"),
            )
        })?;
        let mut cmd = self.0.command(inv, &dir)?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| FnError::internal(e.to_string()))?;
        let addr = listener
            .local_addr()
            .map_err(|e| FnError::internal(e.to_string()))?;
        cmd.env("AWS_LAMBDA_RUNTIME_API", addr.to_string());
        let mut child = cmd.spawn().map_err(|e| {
            FnError::new(
                "Runtime.InvalidRuntime",
                format!("Could not start {}: {e}", inv.runtime),
            )
        })?;
        let output = [
            child.stdout.take().map(|s| Box::new(s) as Output),
            child.stderr.take().map(|s| Box::new(s) as Output),
        ]
        .into_iter()
        .flatten()
        .collect();
        Ok(Launched {
            transport: Transport::RuntimeApi {
                api: listener,
                peer: None,
            },
            start_timeout: None,
            output,
            child: Box::new(Process(child)),
        })
    }
}

use crate::{zip, FnError, Invocation, Outcome};

const SHIM_PY: &str = include_str!("shims/python.py");
const SHIM_NODE: &str = include_str!("shims/node.js");
const LOG_CAP: usize = 1 << 20;
/// What a runtime may send in one request; Lambda's responses are at most 6 MB. User code
/// writes these lengths, so none of them sizes an allocation unchecked.
const MAX_BODY: usize = 32 << 20;
const MAX_HEAD: u64 = 64 << 10;

pub(crate) struct Job {
    pub(crate) id: String,
    pub(crate) payload: Bytes,
    pub(crate) deadline_ms: u128,
    arn: String,
    client_context: Option<String>,
    pub(crate) content_type: Option<String>,
    pub(crate) reply: Reply,
}

#[derive(Default)]
pub(crate) struct Shared {
    /// Signalled once the runtime has asked for work or failed to start.
    pub(crate) ready: Notify,
    current: Mutex<Option<(String, Reply)>>,
    init_error: Mutex<Option<Bytes>>,
    pub(crate) logs: Mutex<String>,
}

/// Where an invocation's response or error body is sent.
pub(crate) type Reply = oneshot::Sender<Result<Bytes, Bytes>>;
/// A pool's configuration digest and its warm workers.
type Pool = (String, Vec<Arc<Worker>>);

/// How long code may take to start before its own timeout begins to count, as in AWS Lambda.
const INIT_LIMIT: Duration = Duration::from_secs(10);

struct Worker {
    jobs: mpsc::Sender<Job>,
    shared: Arc<Shared>,
    exited: watch::Receiver<Option<i32>>,
    kill: Mutex<Option<oneshot::Sender<()>>>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Ok(mut k) = self.kill.lock() {
            if let Some(k) = k.take() {
                let _ = k.send(());
            }
        }
        self.server.abort();
    }
}

#[derive(Default)]
pub struct ProcessRuntime {
    root: Mutex<Option<PathBuf>>,
    pools: Mutex<HashMap<String, Pool>>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A name no other writer in this or another process is using.
fn staging(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp{}-{n}", std::process::id()));
    name.into()
}

/// Replaces `path` in one step. Runtimes share the shim directory, and an interpreter must
/// never start on a file another of them is part way through writing.
fn publish(path: &Path, content: &str) -> std::io::Result<()> {
    let current = || std::fs::read(path).is_ok_and(|c| c == content.as_bytes());
    if current() {
        return Ok(());
    }
    let tmp = staging(path);
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path).or_else(|e| {
        let _ = std::fs::remove_file(&tmp);
        if current() {
            Ok(())
        } else {
            Err(e)
        }
    })
}

/// Lays out a function's code in `dir`, marked ready once all of it is there.
fn unpack(inv: &Invocation, dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    for (path, bytes) in &inv.files {
        let p = dir.join(path);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
    }
    if zip::is_zip(&inv.code) {
        zip::extract(&inv.code, dir)?;
    }
    std::fs::write(dir.join(".ready"), b"").map_err(|e| e.to_string())
}

impl ProcessRuntime {
    fn root(&self) -> Result<PathBuf, String> {
        let mut g = lock(&self.root);
        if let Some(r) = &*g {
            return Ok(r.clone());
        }
        let r = std::env::temp_dir().join(format!("mcle-functions-{}", std::process::id()));
        std::fs::create_dir_all(r.join("shims")).map_err(|e| e.to_string())?;
        publish(&r.join("shims/python.py"), SHIM_PY).map_err(|e| e.to_string())?;
        publish(&r.join("shims/node.js"), SHIM_NODE).map_err(|e| e.to_string())?;
        *g = Some(r.clone());
        Ok(r)
    }

    pub(crate) fn code_dir(&self, inv: &Invocation) -> Result<PathBuf, String> {
        let mut h = Sha256::new();
        h.update((inv.code.len() as u64).to_le_bytes());
        h.update(&inv.code);
        for (path, bytes) in &inv.files {
            h.update((path.len() as u64).to_le_bytes());
            h.update(path.as_bytes());
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        }
        let digest = hex(&h.finalize()[..16]);
        let dir = self.root()?.join("code").join(&digest);
        if dir.join(".ready").exists() {
            return Ok(dir);
        }
        // Concurrent cold starts each unpack their own copy; the first rename wins.
        let tmp = staging(&dir);
        if let Err(e) = unpack(inv, &tmp) {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, &dir) {
            let _ = std::fs::remove_dir_all(&tmp);
            if !dir.join(".ready").exists() {
                return Err(e.to_string());
            }
        }
        Ok(dir)
    }

    fn command(&self, inv: &Invocation, dir: &Path) -> Result<tokio::process::Command, FnError> {
        let rt = inv.runtime.as_str();
        let shims = self.root().map_err(FnError::internal)?.join("shims");
        let mut cmd = if rt.starts_with("python") {
            let py = std::env::var("MCLE_PYTHON").unwrap_or_else(|_| "python3".into());
            let mut c = tokio::process::Command::new(py);
            c.arg("-u").arg(shims.join("python.py"));
            c
        } else if rt.starts_with("node") {
            let node = std::env::var("MCLE_NODE").unwrap_or_else(|_| "node".into());
            let mut c = tokio::process::Command::new(node);
            c.arg(shims.join("node.js"));
            c
        } else if rt.starts_with("provided") || rt == "go1.x" {
            let boot = dir.join("bootstrap");
            if !boot.exists() {
                return Err(FnError::new(
                    "Runtime.InvalidEntrypoint",
                    "Couldn't find valid bootstrap(s): [/var/task/bootstrap /opt/bootstrap]",
                ));
            }
            tokio::process::Command::new(boot)
        } else {
            return Err(FnError::new(
                "Runtime.InvalidRuntime",
                format!("The runtime {rt} is not available in process mode"),
            ));
        };
        cmd.current_dir(dir)
            .env_clear()
            .envs(base_env())
            .envs(&inv.env)
            .env("LAMBDA_TASK_ROOT", dir)
            .env("_HANDLER", &inv.handler)
            .env("MCLE_SHIM_FLAVOR", inv.flavor.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(cmd)
    }

    async fn spawn(launcher: &dyn Launcher, inv: &Invocation) -> Result<Arc<Worker>, FnError> {
        let Launched {
            transport,
            start_timeout,
            output,
            mut child,
        } = launcher.launch(inv).await?;
        let shared = Arc::new(Shared::default());
        for out in output {
            let sh = shared.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let mut part = (&mut lines).take(MAX_HEAD);
                    if !matches!(part.read_until(b'\n', &mut line).await, Ok(n) if n > 0) {
                        break;
                    }
                    let text = String::from_utf8_lossy(&line);
                    let mut l = lock(&sh.logs);
                    if l.len() < LOG_CAP {
                        l.push_str(text.trim_end_matches(['\n', '\r']));
                        l.push('\n');
                    }
                }
            });
        }
        let (exit_tx, exited) = watch::channel(None);
        let (kill_tx, kill_rx) = oneshot::channel::<()>();
        tokio::spawn(async move {
            tokio::select! {
                code = child.wait() => { let _ = exit_tx.send(Some(code)); }
                _ = kill_rx => { child.kill().await; let _ = exit_tx.send(Some(-9)); }
            }
        });
        let (jobs, rx) = mpsc::channel::<Job>(1);
        let rx = Arc::new(tokio::sync::Mutex::new(rx));
        let sh = shared.clone();
        let server = match transport {
            Transport::RuntimeApi { api, peer } => tokio::spawn(async move {
                while let Ok((sock, from)) = api.accept().await {
                    if peer.is_none_or(|p| p == from.ip()) {
                        tokio::spawn(serve(sock, rx.clone(), sh.clone()));
                    }
                }
            }),
            #[cfg(unix)]
            Transport::Fn { dir } => tokio::spawn(crate::fnproto::serve(dir, rx, sh)),
        };
        if let Some(limit) = start_timeout {
            let mut gone = exited.clone();
            tokio::select! {
                _ = shared.ready.notified() => {}
                _ = async { let _ = gone.wait_for(|s| s.is_some()).await.map(|_| ()); } => {}
                _ = tokio::time::sleep(limit) => {
                    server.abort();
                    let _ = kill_tx.send(());
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let logs = lock(&shared.logs).clone();
                    let tail: String = logs.lines().rev().take(20).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                    return Err(FnError::new(
                        "Runtime.InitError",
                        format!(
                            "The container did not ask for an invocation within {}s: it cannot reach MCLE on the container network, or the image has no runtime interface client. {tail}",
                            limit.as_secs()
                        ),
                    ));
                }
            }
        } else {
            let mut gone = exited.clone();
            tokio::select! {
                _ = shared.ready.notified() => {}
                _ = async { let _ = gone.wait_for(|s| s.is_some()).await.map(|_| ()); } => {}
                _ = tokio::time::sleep(INIT_LIMIT) => {}
            }
        }
        Ok(Arc::new(Worker {
            jobs,
            shared,
            exited,
            kill: Mutex::new(Some(kill_tx)),
            server,
        }))
    }

    fn take_idle(&self, inv: &Invocation, digest: &str) -> Option<Arc<Worker>> {
        let mut pools = lock(&self.pools);
        let entry = pools
            .entry(inv.function.clone())
            .or_insert_with(|| (digest.to_string(), Vec::new()));
        if entry.0 != digest {
            *entry = (digest.to_string(), Vec::new());
        }
        while let Some(w) = entry.1.pop() {
            if w.exited.borrow().is_none() {
                return Some(w);
            }
        }
        None
    }

    fn give_back(&self, inv: &Invocation, digest: &str, w: Arc<Worker>) {
        let mut pools = lock(&self.pools);
        if let Some(entry) = pools.get_mut(&inv.function) {
            if entry.0 == digest {
                entry.1.push(w);
            }
        }
    }

    /// Drops the warm workers of every pool whose key starts with `prefix`.
    pub fn evict(&self, prefix: &str) {
        lock(&self.pools).retain(|k, _| !k.starts_with(prefix));
    }

    /// Kills the warm workers and waits for them to exit, so that none outlives the runtime
    /// that would reap it.
    pub async fn stop(&self) {
        let workers: Vec<Arc<Worker>> = lock(&self.pools).drain().flat_map(|(_, p)| p.1).collect();
        for w in workers {
            if let Some(kill) = lock(&w.kill).take() {
                let _ = kill.send(());
            }
            let mut exited = w.exited.clone();
            let gone = exited.wait_for(|s| s.is_some());
            let _ = tokio::time::timeout(Duration::from_secs(1), gone).await;
        }
    }

    pub async fn invoke(&self, inv: &Invocation) -> Outcome {
        self.invoke_with(&ProcessLauncher(self), inv).await
    }

    pub(crate) async fn invoke_with(&self, launcher: &dyn Launcher, inv: &Invocation) -> Outcome {
        let digest = config_digest(inv);
        let id = inv.request_id.clone();
        let start = Instant::now();
        let worker = match self.take_idle(inv, &digest) {
            Some(w) => w,
            None => match Self::spawn(launcher, inv).await {
                Ok(w) => w,
                Err(e) => return Outcome::failed(id, e, String::new(), start),
            },
        };
        let log_start = lock(&worker.shared.logs).len();
        let (reply, rx) = oneshot::channel();
        let deadline = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            + inv.timeout.as_millis();
        let job = Job {
            id: id.clone(),
            payload: inv.payload.clone(),
            deadline_ms: deadline,
            arn: inv.arn.clone(),
            client_context: inv.client_context.clone(),
            content_type: inv.image.as_ref().and_then(|i| i.content_type()),
            reply,
        };
        if worker.jobs.send(job).await.is_err() {
            return Outcome::failed(
                id,
                FnError::new("Runtime.ExitError", "Runtime exited before the invocation"),
                String::new(),
                start,
            );
        }
        let mut exited = worker.exited.clone();
        let result = tokio::select! {
            r = rx => r.ok(),
            _ = tokio::time::sleep(inv.timeout) => {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let logs = take_logs(&worker, log_start);
                drop(worker);
                let secs = inv.timeout.as_secs_f64();
                let msg = format!("Task timed out after {secs:.2} seconds");
                return Outcome::failed(id, FnError::new("Sandbox.Timedout", msg), logs, start);
            }
            _ = async { let _ = exited.wait_for(|s| s.is_some()).await.map(|_| ()); } => None,
        };
        tokio::time::sleep(launcher.log_delay()).await;
        let logs = take_logs(&worker, log_start);
        match result {
            Some(Ok(body)) => {
                self.give_back(inv, &digest, worker);
                Outcome::ok(id, body, logs, start)
            }
            Some(Err(body)) => {
                self.give_back(inv, &digest, worker);
                Outcome::handled_error(id, body, logs, start)
            }
            None => {
                let init = lock(&worker.shared.init_error).clone();
                let code = (*worker.exited.borrow()).unwrap_or(-1);
                match init {
                    Some(body) => Outcome::init_error(id, body, logs, start),
                    None => Outcome::failed(
                        id,
                        FnError::new(
                            "Runtime.ExitError",
                            format!("RequestId: {} Error: Runtime exited with error: exit status {code}", inv.request_id),
                        ),
                        logs,
                        start,
                    ),
                }
            }
        }
    }
}

fn take_logs(w: &Worker, from: usize) -> String {
    lock(&w.shared.logs)
        .get(from..)
        .unwrap_or_default()
        .to_string()
}

fn base_env() -> BTreeMap<String, String> {
    [
        "PATH",
        "HOME",
        "LANG",
        "TMPDIR",
        "SYSTEMROOT",
        "PYTHONPATH",
        "NODE_PATH",
    ]
    .iter()
    .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
    .collect()
}

fn config_digest(inv: &Invocation) -> String {
    let mut h = Sha256::new();
    h.update(&inv.code);
    for (p, b) in &inv.files {
        h.update(p.as_bytes());
        h.update(b);
    }
    h.update(inv.runtime.as_bytes());
    h.update(inv.handler.as_bytes());
    h.update(inv.flavor.as_str().as_bytes());
    if let Some(image) = &inv.image {
        h.update(image.digest_input(inv.memory_mb));
    }
    for (k, v) in &inv.env {
        h.update(k.as_bytes());
        h.update([0]);
        h.update(v.as_bytes());
        h.update([0]);
    }
    hex(&h.finalize()[..16])
}

struct Req {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

pub(crate) async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R) -> Option<String> {
    let mut line = String::new();
    let n = r.take(MAX_HEAD).read_line(&mut line).await.ok()?;
    (n > 0 && line.ends_with('\n')).then_some(line)
}

/// The header lines of a message, names in lower case.
pub(crate) async fn read_headers<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
) -> Option<Vec<(String, String)>> {
    let mut headers = Vec::new();
    loop {
        let h = read_line(r).await?;
        let h = h.trim_end();
        if h.is_empty() {
            return Some(headers);
        }
        if headers.len() == 200 {
            return None;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
}

pub(crate) async fn read_body<R: tokio::io::AsyncBufRead + Unpin>(
    r: &mut R,
    headers: &[(String, String)],
) -> Option<Vec<u8>> {
    let get = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let mut body = Vec::new();
    if get("transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
        loop {
            let sz = read_line(r).await?;
            let n = usize::from_str_radix(sz.trim().split(';').next()?, 16).ok()?;
            if n > MAX_BODY - body.len() {
                return None;
            }
            let mut chunk = vec![0; n + 2];
            r.read_exact(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
    } else if let Some(n) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        if n > MAX_BODY {
            return None;
        }
        body.resize(n, 0);
        r.read_exact(&mut body).await.ok()?;
    }
    Some(body)
}

async fn read_req<R: tokio::io::AsyncBufRead + Unpin>(r: &mut R) -> Option<Req> {
    let line = read_line(r).await?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let headers = read_headers(r).await?;
    let body = read_body(r, &headers).await?;
    Some(Req {
        method,
        path,
        headers,
        body,
    })
}

async fn respond(w: &mut TcpStream, status: u16, headers: &[(&str, String)], body: &[u8]) -> bool {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\n",
        if status < 300 { "OK" } else { "Error" },
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    w.write_all(head.as_bytes()).await.is_ok() && w.write_all(body).await.is_ok()
}

async fn serve(
    sock: TcpStream,
    jobs: Arc<tokio::sync::Mutex<mpsc::Receiver<Job>>>,
    sh: Arc<Shared>,
) {
    let _ = sock.set_nodelay(true);
    let mut conn = BufReader::new(sock);
    while let Some(req) = read_req(&mut conn).await {
        let path = req.path.trim_start_matches("/2018-06-01/runtime");
        let accepted = [("Content-Type", "application/json".to_string())];
        let ok = match (req.method.as_str(), path) {
            ("GET", "/invocation/next") => {
                sh.ready.notify_one();
                let job = jobs.lock().await.recv().await;
                let Some(job) = job else { return };
                let mut headers = vec![
                    ("Content-Type", "application/json".to_string()),
                    ("Lambda-Runtime-Aws-Request-Id", job.id.clone()),
                    ("Lambda-Runtime-Deadline-Ms", job.deadline_ms.to_string()),
                    ("Lambda-Runtime-Invoked-Function-Arn", job.arn.clone()),
                    (
                        "Lambda-Runtime-Trace-Id",
                        format!(
                            "Root=1-{}",
                            &job.id.replace('-', "")[..24.min(job.id.len())]
                        ),
                    ),
                ];
                if let Some(cc) = &job.client_context {
                    headers.push(("Lambda-Runtime-Client-Context", cc.clone()));
                }
                let payload = job.payload.clone();
                *lock(&sh.current) = Some((job.id, job.reply));
                respond(conn.get_mut(), 200, &headers, &payload).await
            }
            ("POST", "/init/error") => {
                sh.ready.notify_one();
                *lock(&sh.init_error) = Some(Bytes::from(req.body));
                respond(conn.get_mut(), 202, &accepted, br#"{"status":"OK"}"#).await
            }
            ("POST", p) if p.starts_with("/invocation/") => {
                let rest = &p["/invocation/".len()..];
                let (id, kind) = rest.rsplit_once('/').unwrap_or((rest, ""));
                let taken = {
                    let mut cur = lock(&sh.current);
                    match cur.take() {
                        Some((cid, reply))
                            if cid == id && (kind == "response" || kind == "error") =>
                        {
                            Some(reply)
                        }
                        other => {
                            *cur = other;
                            None
                        }
                    }
                };
                if let Some(reply) = taken {
                    let body = Bytes::from(req.body);
                    let _ = reply.send(if kind == "response" {
                        Ok(body)
                    } else {
                        Err(body)
                    });
                    respond(conn.get_mut(), 202, &accepted, br#"{"status":"OK"}"#).await
                } else {
                    respond(
                        conn.get_mut(),
                        400,
                        &accepted,
                        br#"{"errorMessage":"Invalid request ID","errorType":"InvalidRequestID"}"#,
                    )
                    .await
                }
            }
            _ => {
                respond(
                    conn.get_mut(),
                    404,
                    &accepted,
                    br#"{"errorMessage":"not found","errorType":"NotFound"}"#,
                )
                .await
            }
        };
        let close = req
            .headers
            .iter()
            .any(|(k, v)| k == "connection" && v.eq_ignore_ascii_case("close"));
        if !ok || close {
            return;
        }
    }
}
