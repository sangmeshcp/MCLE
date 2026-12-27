//! The one place that starts, labels and reaps containers, through a Docker-compatible CLI
//! (RFC 0009). Every value goes to the CLI as one argument of its own or inside a `--x=value`
//! argument, so none can be read as an option.

use mcle_sdk::traits::{Container, ContainerSpec, ExecutionBackend, Network};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

/// Set on everything MCLE creates; nothing without it is ever removed.
pub const LABEL: &str = "mcle.sidecar";
/// The process that created a container.
pub const OWNER: &str = "mcle.owner";
/// Where that process's id means something: a container CLI may be shared by several machines
/// or process namespaces, and a process of another cannot be seen from this one.
pub const PLACE: &str = "mcle.place";
/// Unique to one start, so that a failed one can be cleaned up.
const START: &str = "mcle.start";
/// Networks carry their owner in their name, which every CLI lists the same way.
pub const NETWORK_PREFIX: &str = "mcle-fn-";

/// The CLI `--sidecars` or `MCLE_SIDECARS` names, unless it says off.
pub fn cli_setting(value: Option<String>) -> Option<PathBuf> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != "off" && s != "none")
        .map(PathBuf::from)
}

pub async fn run(cli: &Path, args: &[String]) -> Result<String, String> {
    run_env(cli, args, &[]).await
}

/// `env` is added to the CLI's own environment and holds only MCLE's own settings.
pub async fn run_env(cli: &Path, args: &[String], env: &[(&str, &Path)]) -> Result<String, String> {
    let out = Command::new(cli)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("cannot run {}: {e}", cli.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{} {} failed: {}",
            cli.display(),
            args.first().map(String::as_str).unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// As [`run_env`], writing `input` to the CLI's standard input: for what must not be on a
/// command line, such as a statement holding a password (`exec -i`).
pub async fn run_input(
    cli: &Path,
    args: &[String],
    env: &[(&str, &str)],
    input: &str,
) -> Result<String, String> {
    let cannot = |e: std::io::Error| format!("cannot run {}: {e}", cli.display());
    let mut child = Command::new(cli)
        .args(args)
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(cannot)?;
    let stdin = child.stdin.take();
    let written = async {
        if let Some(mut stdin) = stdin {
            // A command that exits without reading it all is judged by its status.
            let _ = stdin.write_all(input.as_bytes()).await;
        }
    };
    let (_, out) = tokio::join!(written, child.wait_with_output());
    let out = out.map_err(cannot)?;
    if !out.status.success() {
        return Err(format!(
            "{} {} failed: {}",
            cli.display(),
            args.first().map(String::as_str).unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Removes containers and their anonymous volumes.
pub async fn remove(cli: &Path, ids: &[String]) {
    let mut args = vec!["rm".to_string(), "-f".to_string(), "-v".to_string()];
    args.extend(ids.iter().cloned());
    if let Err(e) = run(cli, &args).await {
        tracing::warn!("removing containers: {e}");
    }
}

fn alive(pid: &str) -> bool {
    let Ok(pid) = pid.parse::<u32>() else {
        return false;
    };
    if cfg!(target_os = "linux") {
        Path::new(&format!("/proc/{pid}")).exists()
    } else {
        // Without a portable liveness check, only what this process owns is reaped.
        true
    }
}

/// This machine and process namespace; empty where it cannot be told.
pub fn place() -> String {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let namespace = std::fs::read_link("/proc/self/ns/pid")
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    format!("{}/{namespace}", host.trim())
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect()
}

/// `list` prints an identifier, an owner and a place per line; returns those whose owner has
/// gone. A container made elsewhere is left alone; one with no place is from an older version.
async fn stale(cli: &Path, owner: &str, list: &[&str]) -> Result<Vec<String>, String> {
    let filter = format!("label={LABEL}=1");
    let format = format!("{{{{.ID}}}} {{{{.Label \"{OWNER}\"}}}} {{{{.Label \"{PLACE}\"}}}}");
    let mut args: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    args.extend(["--filter".into(), filter, "--format".into(), format]);
    let out = run(cli, &args).await?;
    let here = place();
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut fields = l.split(' ');
            let id = fields.next().unwrap_or_default();
            let by = fields.next().unwrap_or_default();
            let at = fields.next().unwrap_or_default();
            let ours = at.is_empty() || at == here;
            (ours && by != owner && !alive(by)).then(|| id.to_string())
        })
        .filter(|id| !id.is_empty())
        .collect())
}

/// Removes containers left behind by an emulator process that no longer runs. Fails when the
/// CLI cannot list containers.
pub async fn reap(cli: &Path, owner: &str) -> Result<(), String> {
    let gone = stale(cli, owner, &["ps", "-a"]).await?;
    if !gone.is_empty() {
        remove(cli, &gone).await;
    }
    reap_networks(cli, owner).await;
    Ok(())
}

async fn reap_networks(cli: &Path, owner: &str) {
    let filter = format!("label={LABEL}=1");
    let args = [
        "network",
        "ls",
        "--filter",
        &filter,
        "--format",
        "{{.Name}}",
    ]
    .map(String::from);
    let names = match run(cli, &args).await {
        Ok(names) => names,
        Err(e) => return tracing::warn!("listing networks: {e}"),
    };
    for name in names.lines() {
        let by = name
            .strip_prefix(NETWORK_PREFIX)
            .and_then(|r| r.split_once('-'))
            .map(|(pid, _)| pid);
        if by.is_some_and(|by| by != owner && !alive(by)) {
            let args = ["network", "rm", name].map(String::from);
            if let Err(e) = run(cli, &args).await {
                tracing::warn!("removing a network: {e}");
            }
        }
    }
}

/// A private directory of this process, for files a container or the CLI reads.
pub fn scratch(prefix: &str) -> std::io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos:x}-{n}", std::process::id()));
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    // Fails if it exists, so a directory another user planted is never used.
    b.create(&dir)?;
    Ok(dir)
}

/// Writes a file only this user can read.
pub fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    std::io::Write::write_all(&mut o.open(path)?, content)
}

/// The environment file both Docker and Podman read: one `NAME=value` per line, taken as is.
fn env_file(spec: &ContainerSpec) -> Result<String, String> {
    let mut out = String::new();
    for (k, v) in &spec.env {
        let name = !k.is_empty()
            && !k.starts_with(|c: char| c.is_ascii_digit())
            && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !name {
            return Err(format!("`{k}` is not an environment variable name"));
        }
        if v.contains(['\n', '\r', '\0']) {
            return Err(format!(
                "the value of {k} has a line break, which a container cannot be given"
            ));
        }
        out.push_str(&format!("{k}={v}\n"));
    }
    Ok(out)
}

/// An image name that cannot be read as an option.
pub fn valid_image(reference: &str) -> bool {
    reference.len() <= 512
        && reference.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
        && reference
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/:@[]".contains(c))
}

#[derive(Clone, Debug)]
pub struct CliBackend {
    cli: PathBuf,
    owner: String,
}

impl CliBackend {
    pub fn new(cli: impl Into<PathBuf>, owner: impl Into<String>) -> Self {
        CliBackend {
            cli: cli.into(),
            owner: owner.into(),
        }
    }

    pub fn cli(&self) -> &Path {
        &self.cli
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The labels that mark something as this process's.
    pub fn labels(&self) -> Vec<String> {
        vec![
            "--label".into(),
            format!("{LABEL}=1"),
            "--label".into(),
            format!("{OWNER}={}", self.owner),
            "--label".into(),
            format!("{PLACE}={}", place()),
        ]
    }

    fn run_args(&self, spec: &ContainerSpec, options: &[String]) -> Result<Vec<String>, String> {
        if !valid_image(&spec.image.reference) {
            return Err(format!(
                "`{}` is not an image reference",
                spec.image.reference
            ));
        }
        let mut args: Vec<String> = vec!["run".into(), "-d".into()];
        args.extend(self.labels());
        for (k, v) in &spec.labels {
            args.push("--label".into());
            args.push(format!("{k}={v}"));
        }
        for p in &spec.ports {
            args.push("-p".into());
            args.push(match p.host_port {
                Some(h) => format!("{}:{h}:{}", p.host_ip, p.container),
                None => format!("{}::{}", p.host_ip, p.container),
            });
        }
        match &spec.network {
            Network::Default => {}
            Network::Named(n) => args.push(format!("--network={n}")),
            Network::SharedWith(id) => args.push(format!("--network=container:{id}")),
        }
        if spec.hardened {
            args.push("--cap-drop=ALL".into());
            args.push("--security-opt=no-new-privileges".into());
        }
        let l = spec.limits;
        if l.memory_mb > 0 {
            args.push(format!("--memory={}m", l.memory_mb));
        }
        if l.cpus > 0 {
            args.push(format!("--cpus={}", l.cpus));
        }
        if l.pids > 0 {
            args.push(format!("--pids-limit={}", l.pids));
        }
        for m in &spec.mounts {
            let source = m.source.display().to_string();
            if source.contains([':', ',']) || m.target.contains([':', ',']) {
                return Err(format!("cannot mount {source}: it has a `:` or a `,`"));
            }
            let mode = if m.read_only { "ro" } else { "rw" };
            args.push(format!("--volume={source}:{}:{mode}", m.target));
        }
        if let Some(dir) = &spec.working_dir {
            args.push(format!("--workdir={dir}"));
        }
        if let Some(first) = spec.entrypoint.first() {
            args.push(format!("--entrypoint={first}"));
        }
        args.extend(options.iter().cloned());
        args.push(spec.image.reference.clone());
        args.extend(spec.entrypoint.iter().skip(1).cloned());
        args.extend(spec.command.iter().cloned());
        Ok(args)
    }

    async fn created(&self, args: &[String]) -> Result<String, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let start = format!(
            "{START}={}-{}",
            self.owner,
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let mut args = args.to_vec();
        args.splice(2..2, ["--label".to_string(), start.clone()]);
        let out = match run(&self.cli, &args).await {
            Ok(out) => out,
            Err(e) => {
                self.discard(&start).await;
                return Err(e);
            }
        };
        let id = out.lines().last().unwrap_or_default().trim().to_string();
        if id.is_empty() || id.starts_with('-') {
            return Err(format!(
                "{} run printed no container id",
                self.cli.display()
            ));
        }
        Ok(id)
    }

    /// Removes what a failed `run` left: it creates the container before it can find that the
    /// entrypoint is missing or a port is taken.
    async fn discard(&self, start: &str) {
        let args = ["ps", "-a", "-q", "--filter", &format!("label={start}")].map(String::from);
        if let Ok(out) = run(&self.cli, &args).await {
            let ids: Vec<String> = out.split_whitespace().map(String::from).collect();
            if !ids.is_empty() {
                remove(&self.cli, &ids).await;
            }
        }
    }

    /// Starts a container and returns its id. The environment goes in a file only this user can
    /// read, so that no value is on a command line.
    pub async fn start(&self, spec: &ContainerSpec) -> Result<String, String> {
        self.start_env_file(spec, &[]).await
    }

    async fn start_env_file(
        &self,
        spec: &ContainerSpec,
        options: &[String],
    ) -> Result<String, String> {
        let mut options = options.to_vec();
        if spec.env.is_empty() {
            return self.created(&self.run_args(spec, &options)?).await;
        }
        let content = env_file(spec)?;
        let dir = scratch("mcle-env").map_err(|e| e.to_string())?;
        let file = dir.join("env");
        let started = async {
            write_private(&file, content.as_bytes()).map_err(|e| e.to_string())?;
            options.push(format!("--env-file={}", file.display()));
            self.created(&self.run_args(spec, &options)?).await
        }
        .await;
        let _ = std::fs::remove_dir_all(&dir);
        started
    }

    /// As [`CliBackend::start`], for an image the daemon must already have: `run` pulls nothing.
    pub async fn start_local(&self, spec: &ContainerSpec) -> Result<String, String> {
        self.start_env_file(spec, &["--pull=never".to_string()])
            .await
    }

    /// As [`CliBackend::start_local`], with further options that MCLE chose itself. Nothing a
    /// request sent may be one of them, other than inside a `--x=value` argument.
    pub async fn start_local_with(
        &self,
        spec: &ContainerSpec,
        options: &[String],
    ) -> Result<String, String> {
        let mut all = vec!["--pull=never".to_string()];
        all.extend_from_slice(options);
        self.start_env_file(spec, &all).await
    }

    /// Waits until the container exits and returns its exit code, or -1 if it cannot be known.
    pub async fn wait(&self, id: &str) -> i32 {
        Command::new(&self.cli)
            .args(["wait", id])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .ok()
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok())
            .unwrap_or(-1)
    }

    /// The container's output as it is written, on the child's stdout and stderr.
    pub fn follow(&self, id: &str) -> std::io::Result<tokio::process::Child> {
        Command::new(&self.cli)
            .args(["logs", "-f", id])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
    }

    /// As [`CliBackend::start`], with the environment on the command line, where other users of
    /// the machine can read it.
    pub async fn start_with_env_arguments(&self, spec: &ContainerSpec) -> Result<String, String> {
        let env: Vec<String> = spec
            .env
            .iter()
            .flat_map(|(k, v)| ["-e".to_string(), format!("{k}={v}")])
            .collect();
        self.created(&self.run_args(spec, &env)?).await
    }

    /// The host port a container port is published on.
    pub async fn port(&self, id: &str, port: u16) -> Result<u16, String> {
        let mapped = run(
            &self.cli,
            &["port".into(), id.into(), format!("{port}/tcp")],
        )
        .await?;
        mapped
            .lines()
            .filter_map(|l| l.trim().rsplit(':').next()?.parse::<u16>().ok())
            .next()
            .ok_or_else(|| format!("no published port for {port} in `{}`", mapped.trim()))
    }

    /// `None` when the CLI could not be asked.
    pub async fn inspect_running(&self, id: &str) -> Option<bool> {
        let out = self.inspect(id, "{{.State.Running}}").await.ok()?;
        Some(out == "true")
    }

    async fn inspect(&self, id: &str, format: &str) -> Result<String, String> {
        let args = ["inspect", "-f", format, id].map(String::from);
        run(&self.cli, &args).await.map(|s| s.trim().to_string())
    }

    /// The container's address on its network.
    pub async fn address(&self, id: &str) -> Result<std::net::IpAddr, String> {
        let out = self
            .inspect(
                id,
                "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}",
            )
            .await?;
        out.split_whitespace()
            .find_map(|a| a.parse().ok())
            .ok_or_else(|| format!("container {id} has no address"))
    }

    /// The end of what the container wrote, on both streams.
    pub async fn output(&self, id: &str, tail: usize) -> Result<String, String> {
        let out = Command::new(&self.cli)
            .args(["logs", "--tail", &tail.to_string(), id])
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| format!("cannot run {}: {e}", self.cli.display()))?;
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        s.push_str(&String::from_utf8_lossy(&out.stderr));
        Ok(s)
    }
}

#[async_trait::async_trait]
impl ExecutionBackend for CliBackend {
    fn name(&self) -> &'static str {
        "cli"
    }

    fn available(&self) -> bool {
        true
    }

    async fn run(&self, spec: ContainerSpec) -> Result<Container, String> {
        let id = self.start(&spec).await?;
        let mut out = Container {
            id: id.clone(),
            ..Default::default()
        };
        for p in &spec.ports {
            match self.port(&id, p.container).await {
                Ok(h) => out.ports.insert(p.container, h),
                Err(e) => {
                    remove(&self.cli, &[id]).await;
                    return Err(e);
                }
            };
        }
        out.ip = self.address(&id).await.ok();
        Ok(out)
    }

    async fn stop(&self, id: &str) -> Result<(), String> {
        run(&self.cli, &["rm", "-f", "-v", id].map(String::from))
            .await
            .map(|_| ())
    }

    async fn running(&self, id: &str) -> Result<bool, String> {
        Ok(self.inspect(id, "{{.State.Running}}").await? == "true")
    }

    async fn logs(&self, id: &str, tail: usize) -> Result<String, String> {
        self.output(id, tail).await
    }

    async fn exec(&self, id: &str, argv: &[String]) -> Result<String, String> {
        let mut args = vec!["exec".to_string(), id.to_string()];
        args.extend(argv.iter().cloned());
        run(&self.cli, &args).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use mcle_sdk::traits::{ImageRef, Limits, Mount};

    fn spec(image: &str) -> ContainerSpec {
        ContainerSpec {
            image: ImageRef {
                reference: image.into(),
                auth: None,
            },
            ..Default::default()
        }
    }

    #[test]
    fn no_value_is_read_as_an_option() {
        for bad in [
            "",
            "--privileged",
            "-v=/:/host",
            "a b",
            "a\nb",
            "a,b",
            "$(x)",
        ] {
            assert!(!valid_image(bad), "{bad}");
            assert!(CliBackend::new("docker", "1")
                .run_args(&spec(bad), &[])
                .is_err());
        }
        for good in [
            "public.ecr.aws/lambda/java:21",
            "127.0.0.1:5000/a/b:v1",
            "img@sha256:00ff",
        ] {
            assert!(valid_image(good), "{good}");
        }
        let mut s = spec("img:1");
        s.entrypoint = vec!["--privileged".into(), "--net=host".into()];
        s.command = vec!["-v".into(), "/:/host".into()];
        s.working_dir = Some("--privileged".into());
        s.labels.insert("k".into(), "--privileged".into());
        let args = CliBackend::new("docker", "1").run_args(&s, &[]).unwrap();
        let at = args.iter().position(|a| a == "img:1").unwrap();
        assert!(!args[..at].iter().any(|a| a == "--privileged"), "{args:?}");
        assert_eq!(args[at + 1..], ["--net=host", "-v", "/:/host"]);
        assert!(args.contains(&"--entrypoint=--privileged".to_string()));
    }

    #[test]
    fn limits_hardening_and_mounts() {
        let mut s = spec("img:1");
        s.hardened = true;
        s.limits = Limits {
            memory_mb: 256,
            cpus: 1,
            pids: 512,
        };
        s.network = Network::Named("net".into());
        s.mounts = vec![Mount {
            source: "/tmp/code".into(),
            target: "/var/task".into(),
            read_only: true,
        }];
        let args = CliBackend::new("docker", "7").run_args(&s, &[]).unwrap();
        for want in [
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=256m",
            "--cpus=1",
            "--pids-limit=512",
            "--network=net",
            "--volume=/tmp/code:/var/task:ro",
            "mcle.sidecar=1",
            "mcle.owner=7",
        ] {
            assert!(args.iter().any(|a| a == want), "{want} in {args:?}");
        }
        assert!(!args
            .iter()
            .any(|a| a.contains("privileged=") || a == "--privileged"));
        s.mounts[0].source = "/tmp/a:/etc".into();
        assert!(CliBackend::new("docker", "7").run_args(&s, &[]).is_err());
    }

    #[test]
    fn env_file_takes_single_lines_and_variable_names() {
        let mut s = spec("img:1");
        s.env.insert("A_1".into(), "x y 'z' \"q\" $H".into());
        assert_eq!(env_file(&s).unwrap(), "A_1=x y 'z' \"q\" $H\n");
        for (k, v) in [
            ("A", "1\nB=2"),
            ("A=B", "1"),
            ("A\nB", "1"),
            ("", "1"),
            ("#A", "1"),
        ] {
            let mut s = spec("img:1");
            s.env.insert(k.into(), v.into());
            assert!(env_file(&s).is_err(), "{k:?}");
        }
    }
}
