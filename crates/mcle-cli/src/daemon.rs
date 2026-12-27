//! Background instances: `start -d`, `stop`, `status`, `logs` and `exec`.
//!
//! State lives in `$XDG_DATA_HOME/mcle/run/<name>/`: `instance.json` (PID), `ports.json` and
//! `env.json` (written by the server once ready) and `mcle.log`.

use crate::client;
use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const DEFAULT_NAME: &str = "default";
const DEFAULT_URL: &str = "http://localhost:4700";
/// Command-line marker that ties a PID to the instance that wrote it.
const ID_FLAG: &str = "--daemon-id";
const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const STOP_GRACE: Duration = Duration::from_secs(10);

#[derive(Args, Clone)]
pub struct DaemonArgs {
    /// Run in the background and return once the emulator is ready.
    #[arg(short = 'd', long)]
    pub detach: bool,
    /// Name of the background instance, to run more than one.
    #[arg(long, default_value = DEFAULT_NAME, requires = "detach")]
    pub name: String,
    /// Seconds `-d` waits for the instance to become ready.
    #[arg(long, default_value = "60", requires = "detach")]
    pub wait_timeout: u64,
    /// Set on the background process by `-d`.
    #[arg(long, hide = true)]
    pub daemon_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Instance {
    pid: u32,
    id: String,
}

fn root() -> Result<PathBuf> {
    Ok(data_dir()?.join("run"))
}

/// `$XDG_DATA_HOME/mcle`, or `~/.local/share/mcle`.
pub fn data_dir() -> Result<PathBuf> {
    let set = |k: &str| {
        std::env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty())
    };
    set("XDG_DATA_HOME")
        .or_else(|| set("HOME").map(|h| h.join(".local/share")))
        .map(|d| d.join("mcle"))
        .context("neither XDG_DATA_HOME nor HOME is set")
}

/// Names become file names, so they cannot contain a path.
pub fn check_name(what: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("bad {what} name `{name}`: use letters, digits, `-`, `_` and `.`");
    }
    Ok(())
}

fn run_dir(name: &str) -> Result<PathBuf> {
    check_name("instance", name)?;
    Ok(root()?.join(name))
}

fn private_options() -> std::fs::OpenOptions {
    let mut o = std::fs::OpenOptions::new();
    o.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(dir)
}

/// Writes through a temporary file so readers never see half a document.
fn write_atomic(path: &Path, doc: &Value) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    private_options()
        .create_new(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(doc.to_string().as_bytes()))
        .and_then(|()| std::fs::rename(&tmp, path))
        .with_context(|| format!("writing {}", path.display()))
}

fn read_doc<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn load(dir: &Path) -> Option<Instance> {
    read_doc(&dir.join("instance.json"))
}

fn forget(dir: &Path) {
    for f in ["instance.json", "ports.json", "env.json"] {
        let _ = std::fs::remove_file(dir.join(f));
    }
}

/// The command line of a live process; `None` once it has exited, zombies included.
#[cfg(unix)]
fn command_line(pid: u32) -> Option<Vec<String>> {
    if Path::new("/proc/self/cmdline").exists() {
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        return Some(
            raw.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect(),
        )
        .filter(|a: &Vec<String>| !a.is_empty());
    }
    let out = Command::new("ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let words: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_string)
        .collect();
    (out.status.success() && !words.is_empty()).then_some(words)
}

#[cfg(not(unix))]
fn command_line(_pid: u32) -> Option<Vec<String>> {
    None
}

/// Whether `pid` is still the process started as this instance, not a reuse of its PID.
fn alive(i: &Instance) -> bool {
    command_line(i.pid).is_some_and(|args| args.windows(2).any(|w| w[0] == ID_FLAG && w[1] == i.id))
}

#[cfg(unix)]
fn stop_process(pid: u32, force: bool) -> Result<()> {
    use rustix::process::{kill_process, Pid, Signal};
    let target = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .with_context(|| format!("{pid} is not a process id"))?;
    let signal = if force { Signal::KILL } else { Signal::TERM };
    match kill_process(target, signal) {
        Err(e) if e != rustix::io::Errno::SRCH => {
            Err(e).with_context(|| format!("stopping process {pid}"))
        }
        _ => Ok(()),
    }
}

#[cfg(not(unix))]
fn stop_process(_pid: u32, _force: bool) -> Result<()> {
    bail!("`stop` is only supported on Linux and macOS")
}

/// Held from the liveness check until the new instance is recorded.
struct StartLock(PathBuf);

impl StartLock {
    fn acquire(dir: &Path) -> Result<Self> {
        let path = dir.join("start.lock");
        for _ in 0..2 {
            match private_options().create_new(true).open(&path) {
                Ok(mut f) => {
                    write!(f, "{}", std::process::id())?;
                    return Ok(StartLock(path));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let owner = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|s| s.trim().parse::<u32>().ok());
                    if owner.is_some_and(|p| command_line(p).is_some()) {
                        break;
                    }
                    let _ = std::fs::remove_file(&path);
                }
                Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
            }
        }
        bail!(
            "another `mcle start -d` is in progress ({})",
            path.display()
        )
    }
}

impl Drop for StartLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn log_tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// Re-runs this binary in the background with the same arguments and waits until it is ready.
pub fn start(name: &str, wait_timeout: u64) -> ExitCode {
    match try_start(name, Duration::from_secs(wait_timeout)) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::from(crate::EXIT_CONFIG)
        }
    }
}

#[cfg(not(unix))]
fn try_start(_name: &str, _timeout: Duration) -> Result<ExitCode> {
    bail!("`start -d` is only supported on Linux and macOS")
}

#[cfg(unix)]
fn try_start(name: &str, timeout: Duration) -> Result<ExitCode> {
    use std::os::unix::process::CommandExt;

    let dir = run_dir(name)?;
    create_private_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let _lock = StartLock::acquire(&dir)?;
    if let Some(i) = load(&dir).filter(alive) {
        bail!("`{name}` is already running (pid {}); stop it first", i.pid);
    }
    forget(&dir);

    let log_path = dir.join("mcle.log");
    let log = private_options()
        .create(true)
        .truncate(true)
        .open(&log_path)
        .with_context(|| format!("opening {}", log_path.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let id = format!("{}-{stamp:x}", std::process::id());
    let mut child = Command::new(std::env::current_exe()?)
        .args(std::env::args_os().skip(1))
        .args([ID_FLAG, &id])
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // Keeps a Ctrl-C in the starting terminal from reaching the instance.
        .process_group(0)
        .spawn()
        .context("starting the background process")?;
    let pid = child.id();
    write_atomic(&dir.join("instance.json"), &json!(Instance { pid, id }))?;

    let deadline = Instant::now() + timeout;
    loop {
        if let Some(ports) = read_doc::<Value>(&dir.join("ports.json")) {
            let url = ports["url"].as_str().unwrap_or_default();
            println!("mcle: started `{name}` (pid {pid}) at {url}");
            return Ok(ExitCode::SUCCESS);
        }
        if let Some(status) = child.try_wait()? {
            forget(&dir);
            eprintln!(
                "mcle: `{name}` exited during startup:\n{}",
                log_tail(&log_path)
            );
            return Ok(ExitCode::from(
                status
                    .code()
                    .and_then(|c| u8::try_from(c).ok())
                    .unwrap_or(1),
            ));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            forget(&dir);
            eprintln!(
                "mcle: `{name}` not ready after {}s:\n{}",
                timeout.as_secs(),
                log_tail(&log_path)
            );
            return Ok(ExitCode::from(crate::EXIT_TIMEOUT));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Called by the background process once it serves requests.
pub fn publish(name: &str, ports: &Value, env: &[(String, String)]) -> Result<()> {
    let dir = run_dir(name)?;
    write_atomic(&dir.join("env.json"), &json!(env))?;
    write_atomic(&dir.join("ports.json"), ports)
}

/// Called by the background process when it shuts down cleanly.
pub fn withdraw(name: &str, id: &str) {
    if let Ok(dir) = run_dir(name) {
        if load(&dir).is_some_and(|i| i.id == id) {
            forget(&dir);
        }
    }
}

fn try_stop(name: &str) -> Result<()> {
    let dir = run_dir(name)?;
    let Some(i) = load(&dir) else {
        bail!("no instance `{name}` is running");
    };
    if !alive(&i) {
        forget(&dir);
        println!("mcle: `{name}` was not running; removed its stale state");
        return Ok(());
    }
    stop_process(i.pid, false)?;
    let gone = |wait: Duration| {
        let deadline = Instant::now() + wait;
        while alive(&i) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    };
    if !gone(STOP_GRACE) {
        // `gone` returned because the process still matches, so the PID is still ours.
        stop_process(i.pid, true)?;
        if !gone(Duration::from_secs(2)) {
            bail!("`{name}` (pid {}) did not exit", i.pid);
        }
    }
    forget(&dir);
    println!("mcle: stopped `{name}` (pid {})", i.pid);
    Ok(())
}

pub fn stop(name: &str) -> ExitCode {
    report(try_stop(name))
}

fn report(r: Result<()>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mcle: {e:#}");
            ExitCode::FAILURE
        }
    }
}

pub async fn get(url: &str) -> Option<(u16, String)> {
    tokio::time::timeout(HTTP_TIMEOUT, client::get(url))
        .await
        .ok()?
        .ok()
}

async fn try_status(name: &str, json_output: bool) -> Result<bool> {
    let dir = run_dir(name)?;
    let instance = load(&dir);
    let ports: Value = read_doc(&dir.join("ports.json")).unwrap_or(Value::Null);
    let state = match &instance {
        None => "stopped",
        Some(i) if !alive(i) => "stale",
        Some(_) if ports.is_null() => "starting",
        Some(_) => match ports["local"].as_str() {
            Some(local) => match get(&format!("{local}/_mcle/ready")).await {
                Some((200, _)) => "running",
                _ => "unresponsive",
            },
            None => "unresponsive",
        },
    };
    let pid = instance
        .filter(|_| !matches!(state, "stale" | "stopped"))
        .map(|i| i.pid);
    if json_output {
        let ports = if pid.is_some() { ports } else { Value::Null };
        println!(
            "{}",
            json!({"name": name, "state": state, "pid": pid, "ports": ports})
        );
    } else {
        match (state, pid) {
            (_, Some(pid)) => {
                let url = ports["url"].as_str().unwrap_or("-");
                println!("{name}: {state} (pid {pid}) {url}");
                for p in ["kafka", "amqp", "registry", "dns"] {
                    if let Some(n) = ports[p].as_u64() {
                        println!("  {p}: {n}");
                    }
                }
            }
            ("stale", None) => println!("{name}: not running (stale state left behind)"),
            _ => println!("{name}: not running"),
        }
    }
    Ok(state == "running")
}

/// Exit 0 only when the instance answers.
pub async fn status(name: &str, json_output: bool) -> ExitCode {
    match try_status(name, json_output).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => report(Err(e)),
    }
}

fn try_logs(name: &str, follow: bool) -> Result<()> {
    let dir = run_dir(name)?;
    let path = dir.join("mcle.log");
    let mut file = std::fs::File::open(&path)
        .with_context(|| format!("no log for `{name}` at {}", path.display()))?;
    let mut out = std::io::stdout();
    let mut buf = Vec::new();
    let mut offset = 0;
    loop {
        // Checked before reading, so lines written just before an exit are not missed.
        let running = follow && load(&dir).is_some_and(|i| alive(&i));
        if file.metadata()?.len() < offset {
            offset = file.seek(SeekFrom::Start(0))?;
        }
        buf.clear();
        offset += file.read_to_end(&mut buf)? as u64;
        if let Err(e) = out.write_all(&buf).and_then(|()| out.flush()) {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                return Ok(());
            }
            return Err(e.into());
        }
        if !running {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

pub fn logs(name: &str, follow: bool) -> ExitCode {
    report(try_logs(name, follow))
}

/// Which emulator a client command talks to.
#[derive(Args, Clone)]
pub struct TargetArgs {
    /// Background instance to use (default: `MCLE_ENDPOINT`, else the instance `default`).
    #[arg(long, conflicts_with = "url")]
    pub name: Option<String>,
    /// Endpoint of an instance started some other way.
    #[arg(long)]
    pub url: Option<String>,
}

pub struct Target {
    pub url: String,
    /// The environment the instance published, when it is a background instance.
    pub env: Option<Vec<(String, String)>>,
}

fn running(name: &str) -> Result<Option<Target>> {
    let dir = run_dir(name)?;
    if !load(&dir).is_some_and(|i| alive(&i)) {
        return Ok(None);
    }
    let ports: Value = read_doc(&dir.join("ports.json")).unwrap_or(Value::Null);
    let env: Option<Vec<(String, String)>> = read_doc(&dir.join("env.json"));
    Ok(match (ports["local"].as_str(), env) {
        (Some(url), Some(env)) => Some(Target {
            url: url.to_string(),
            env: Some(env),
        }),
        _ => None,
    })
}

pub fn target(args: &TargetArgs) -> Result<Target> {
    let remote = |url: String| Target {
        url: url.trim_end_matches('/').to_string(),
        env: None,
    };
    if let Some(url) = &args.url {
        return Ok(remote(url.clone()));
    }
    if let Some(name) = &args.name {
        return running(name)?.ok_or_else(|| anyhow!("instance `{name}` is not running"));
    }
    let background = running(DEFAULT_NAME).ok().flatten();
    Ok(
        match std::env::var("MCLE_ENDPOINT")
            .ok()
            .filter(|u| !u.is_empty())
        {
            // The variable `mcle env` printed for the background instance still means it.
            Some(url) => background
                .filter(|b| {
                    b.env
                        .iter()
                        .flatten()
                        .any(|(k, v)| k == "MCLE_ENDPOINT" && *v == url)
                })
                .unwrap_or_else(|| remote(url)),
            None => background.unwrap_or_else(|| remote(DEFAULT_URL.into())),
        },
    )
}

/// The variables of an instance that did not publish them. Trust variables are added only
/// when the local CA is the one that instance uses.
async fn remote_env(url: &str) -> Result<Vec<(String, String)>> {
    let body = match get(&format!("{url}/_mcle/env")).await {
        Some((200, body)) => body,
        _ => bail!("no running instance at {url} (start one with `mcle start -d`)"),
    };
    let vars: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&body).context("reading /_mcle/env")?;
    let mut env: Vec<(String, String)> = vars.into_iter().collect();
    if let Some((200, pem)) = get(&format!("{url}/_mcle/ca.pem")).await {
        let dir = mcle_gateway::tls::default_dir();
        let local = dir
            .filter(|d| {
                std::fs::read_to_string(d.join("ca.pem")).is_ok_and(|c| c.trim() == pem.trim())
            })
            .and_then(|d| mcle_gateway::tls::LocalCa::load_or_create(Some(&d)).ok());
        match local {
            Some(ca) => env.extend(crate::trust_env(&ca, None)),
            None => eprintln!(
                "mcle: HTTPS clients will not trust {url}; its CA is not in the local CA directory"
            ),
        }
    }
    Ok(env)
}

/// Replaces this process with `command`, so its exit code and signals are the caller's own.
pub async fn exec(args: &TargetArgs, command: &[String]) -> ExitCode {
    let env = async {
        let t = target(args)?;
        match t.env {
            Some(env) => Ok(env),
            None => remote_env(&t.url).await,
        }
    };
    let env: Result<Vec<(String, String)>> = env.await;
    let env = match env {
        Ok(env) => env,
        Err(e) => return report(Err(e)),
    };
    let Some((program, rest)) = command.split_first() else {
        return report(Err(anyhow!("missing command after --")));
    };
    let mut cmd = Command::new(program);
    cmd.args(rest).envs(env);
    #[cfg(unix)]
    let failed = {
        use std::os::unix::process::CommandExt;
        cmd.exec()
    };
    #[cfg(not(unix))]
    let failed = match cmd.status() {
        Ok(s) => return ExitCode::from(s.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1)),
        Err(e) => e,
    };
    eprintln!("mcle: cannot run `{program}`: {failed}");
    ExitCode::from(crate::EXIT_CONFIG)
}
