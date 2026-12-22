//! `mcle doctor`: local problems that commonly stop clients from reaching the emulator.

use crate::daemon;
use std::net::{TcpListener, UdpSocket};
use std::process::{Command, ExitCode, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, PartialEq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

struct Check {
    level: Level,
    what: String,
    fix: Option<String>,
}

fn ok(what: impl Into<String>) -> Check {
    Check {
        level: Level::Ok,
        what: what.into(),
        fix: None,
    }
}

fn warn(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        level: Level::Warn,
        what: what.into(),
        fix: Some(fix.into()),
    }
}

fn fail(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        level: Level::Fail,
        what: what.into(),
        fix: Some(fix.into()),
    }
}

async fn ports(out: &mut Vec<Check>) {
    // A running instance explains the ports it holds.
    let info: serde_json::Value = daemon::get("http://127.0.0.1:4700/_mcle/info")
        .await
        .filter(|(s, _)| *s == 200)
        .and_then(|(_, b)| serde_json::from_str(&b).ok())
        .filter(|v: &serde_json::Value| v["name"] == "mcle")
        .unwrap_or_default();
    for (name, port, flag) in [
        ("http", 4700u16, "--port"),
        ("kafka", 9092, "--kafka-port"),
        ("amqp", 5672, "--amqp-port"),
        ("registry", 5000, "--registry-port"),
        ("dns", 5353, "--dns-port"),
    ] {
        let tcp = TcpListener::bind(("127.0.0.1", port)).is_ok();
        let udp = name != "dns" || UdpSocket::bind(("127.0.0.1", port)).is_ok();
        out.push(if tcp && udp {
            ok(format!("port {port} ({name}) is free"))
        } else if info["ports"][name].as_u64() == Some(u64::from(port)) {
            ok(format!("port {port} ({name}) is held by a running mcle"))
        } else {
            let fix = format!("stop the process using it, or start with `{flag} 0`");
            let what = format!("port {port} ({name}) is in use");
            // Only a busy HTTP port stops `mcle start`; the others are skipped.
            if name == "http" {
                fail(what, fix)
            } else {
                warn(what, fix)
            }
        });
    }
}

fn ca_trust(out: &mut Vec<Check>) {
    let Some(dir) = mcle_gateway::tls::default_dir() else {
        out.push(warn(
            "no directory for the local CA",
            "set HOME or MCLE_CA_DIR, or HTTPS certificates change on every start",
        ));
        return;
    };
    let Ok(ca) = std::fs::read_to_string(dir.join("ca.pem")) else {
        out.push(ok(format!(
            "no local CA yet; `mcle start` creates it in {}",
            dir.display()
        )));
        return;
    };
    let mut stale = Vec::new();
    for var in [
        "SSL_CERT_FILE",
        "REQUESTS_CA_BUNDLE",
        "AWS_CA_BUNDLE",
        "CURL_CA_BUNDLE",
        "NODE_EXTRA_CA_CERTS",
    ] {
        if let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) {
            if !std::fs::read_to_string(&path).is_ok_and(|b| b.contains(ca.trim())) {
                stale.push(var);
            }
        }
    }
    out.push(if stale.is_empty() {
        ok(format!("local CA in {}", dir.display()))
    } else {
        warn(
            format!(
                "{} set without the MCLE CA, so HTTPS clients reject it",
                stale.join(", ")
            ),
            "run the client through `mcle exec -- <cmd>`, or `eval \"$(mcle env)\"`",
        )
    });
}

fn env_any(names: [&str; 2]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}

/// Whether `NO_PROXY` keeps both local names off the proxy.
fn bypasses_local(no_proxy: &str) -> bool {
    let listed: Vec<&str> = no_proxy.split(',').map(str::trim).collect();
    listed.contains(&"*")
        || ["localhost", "127.0.0.1"]
            .iter()
            .all(|h| listed.contains(h))
}

fn proxy(out: &mut Vec<Check>) {
    let set = env_any(["HTTPS_PROXY", "https_proxy"]).or(env_any(["HTTP_PROXY", "http_proxy"]));
    let no_proxy = env_any(["NO_PROXY", "no_proxy"]).unwrap_or_default();
    out.push(if set.is_none() {
        ok("no HTTP proxy set")
    } else if bypasses_local(&no_proxy) {
        ok("HTTP proxy set, and NO_PROXY covers localhost and 127.0.0.1")
    } else {
        fail(
            "an HTTP proxy is set and NO_PROXY misses localhost or 127.0.0.1",
            "export NO_PROXY=localhost,127.0.0.1",
        )
    });
}

fn clock(out: &mut Vec<Check>) {
    // 2025-01-01; a clock before this is unset, and certificates and signatures fail.
    const EARLIEST: u64 = 1_735_689_600;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    out.push(if now < EARLIEST {
        fail(
            "the system clock is far in the past",
            "synchronise the clock (NTP)",
        )
    } else if let Some(c) = std::env::var("MCLE_CLOCK")
        .ok()
        .filter(|c| c.starts_with("fixed:"))
    {
        warn(
            format!("MCLE_CLOCK={c} freezes the emulator's time"),
            "unset MCLE_CLOCK unless a test needs a fixed time",
        )
    } else {
        ok("system clock is plausible")
    });
}

fn runs(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn tools(out: &mut Vec<Check>) {
    let sidecars = std::env::var("MCLE_SIDECARS")
        .ok()
        .filter(|s| !s.is_empty());
    let found = sidecars
        .iter()
        .map(String::as_str)
        .chain(["docker", "podman"])
        .find(|p| runs(p));
    out.push(match found {
        Some(p) => ok(format!("container CLI: {p}")),
        None => warn(
            "no container CLI (only `--sidecars` needs one)",
            "install Docker or Podman to run real database servers",
        ),
    });
    for (var, default) in [("MCLE_PYTHON", "python3"), ("MCLE_NODE", "node")] {
        let program = std::env::var(var).unwrap_or_else(|_| default.into());
        out.push(if runs(&program) {
            ok(format!("{program} found"))
        } else {
            warn(
                format!("{program} not found, so its functions cannot run"),
                format!("install {default}, or set {var} to its path"),
            )
        });
    }
}

/// Exit 1 if any check fails; warnings do not.
pub async fn run() -> ExitCode {
    let mut checks = Vec::new();
    ports(&mut checks).await;
    ca_trust(&mut checks);
    proxy(&mut checks);
    clock(&mut checks);
    tools(&mut checks);
    for c in &checks {
        let tag = match c.level {
            Level::Ok => "ok  ",
            Level::Warn => "warn",
            Level::Fail => "FAIL",
        };
        println!("{tag}  {}", c.what);
        if let Some(fix) = &c.fix {
            println!("      fix: {fix}");
        }
    }
    if checks.iter().any(|c| c.level == Level::Fail) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_proxy_needs_both_local_names() {
        assert!(bypasses_local("localhost, 127.0.0.1,example.com"));
        assert!(bypasses_local("*"));
        assert!(!bypasses_local("localhost"));
        assert!(!bypasses_local(""));
    }
}
