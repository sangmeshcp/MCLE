//! `start -d`, `status`, `exec`, `logs`, `stop`, and the seeding the management API adds.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// A private data directory; stops the instances it started when dropped.
struct Home {
    dir: PathBuf,
}

impl Home {
    fn new(test: &str) -> Home {
        let dir = std::env::temp_dir().join(format!("mcle-daemon-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Home { dir }
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mcle"));
        c.args(args)
            .env("XDG_DATA_HOME", &self.dir)
            .env("NO_PROXY", "localhost,127.0.0.1")
            .env_remove("MCLE_ENDPOINT")
            .env_remove("MCLE_PORT")
            .env_remove("MCLE_SANDBOX");
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd(args).output().unwrap()
    }

    /// `start -d` on free ports; returns the instance's state document.
    fn start(&self, name: &str, extra: &[&str]) -> Value {
        let mut args = vec!["start", "-d", "--name", name, "--port", "0"];
        args.extend(extra);
        let out = self.run(&args);
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("started"), "{}", text(&out));
        self.status(name)
    }

    fn status(&self, name: &str) -> Value {
        let out = self.run(&["status", "--name", name, "--json"]);
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn state_file(&self, name: &str, file: &str) -> PathBuf {
        self.dir.join("mcle/run").join(name).join(file)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Ok(entries) = std::fs::read_dir(self.dir.join("mcle/run")) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                self.run(&["stop", "--name", &name]);
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Running (and not a zombie waiting to be reaped).
fn running(pid: u64) -> bool {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&out.stdout);
    !stat.trim().is_empty() && !stat.trim().starts_with('Z')
}

fn http(port: u64, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
    let mut s = TcpStream::connect(("127.0.0.1", port as u16)).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    s.read_to_string(&mut resp).unwrap();
    let status = resp.split(' ').nth(1).unwrap().parse().unwrap();
    let body = resp.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (
        status,
        serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.into())),
    )
}

#[test]
fn lifecycle() {
    let home = Home::new("lifecycle");
    let st = home.start("default", &[]);
    assert_eq!(st["state"], "running");
    let pid = st["pid"].as_u64().unwrap();
    let port = st["ports"]["http"].as_u64().unwrap();
    assert_ne!(port, 0);
    assert_eq!(http(port, "GET", "/_mcle/health", &[], "").0, 200);

    let out = home.run(&["start", "-d", "--port", "0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(text(&out).contains("already running"));

    // exec: variables, exit code and signals are the command's own.
    let out = home.run(&[
        "exec",
        "--",
        "sh",
        "-c",
        "echo $AWS_ENDPOINT_URL $MCLE_KAFKA_BOOTSTRAP; exit 7",
    ]);
    assert_eq!(out.status.code(), Some(7), "{}", text(&out));
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(printed.contains(&format!(":{port}")), "{printed}");
    assert_eq!(printed.split_whitespace().count(), 2, "{printed}");
    let out = home.run(&["exec", "--", "sh", "-c", "kill -TERM $$"]);
    assert_eq!(out.status.signal(), Some(15));
    let url = format!("http://127.0.0.1:{port}");
    let out = home.run(&[
        "exec",
        "--url",
        &url,
        "--",
        "sh",
        "-c",
        "echo $MCLE_ENDPOINT",
    ]);
    assert!(text(&out).contains(&format!(":{port}")), "{}", text(&out));
    let out = home.run(&["exec", "--", "/no/such/program"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));

    let out = home.run(&["logs"]);
    assert!(text(&out).contains("listening on"), "{}", text(&out));
    let follow = home
        .cmd(&["logs", "-f"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();

    let out = home.run(&["stop"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!running(pid), "the instance outlived `stop`");
    // `logs -f` ends once the instance does.
    let followed = follow.wait_with_output().unwrap();
    assert!(followed.status.success());
    assert!(String::from_utf8_lossy(&followed.stdout).contains("listening on"));

    assert_eq!(home.status("default")["state"], "stopped");
    assert_eq!(home.run(&["status"]).status.code(), Some(1));
    assert_eq!(home.run(&["stop"]).status.code(), Some(1));
    let out = home.run(&["exec", "--name", "default", "--", "true"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
}

#[test]
fn stale_state_never_signals_another_process() {
    let home = Home::new("stale");
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    let dir = home.state_file("default", "");
    let plant = || {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            home.state_file("default", "instance.json"),
            json!({"pid": other.id(), "id": "1-1"}).to_string(),
        )
        .unwrap();
    };

    plant();
    assert_eq!(home.status("default")["state"], "stale");
    let out = home.run(&["stop"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("stale"), "{}", text(&out));
    assert!(
        running(other.id().into()),
        "`stop` killed an unrelated process"
    );
    assert!(!home.state_file("default", "instance.json").exists());

    plant();
    std::fs::write(home.state_file("default", "start.lock"), "999999999").unwrap();
    assert_eq!(home.start("default", &[])["state"], "running");
    assert!(running(other.id().into()));

    // A killed instance leaves state behind, which the next start replaces.
    let pid = home.status("default")["pid"].as_u64().unwrap();
    assert!(Command::new("kill")
        .args(["-s", "KILL", &pid.to_string()])
        .status()
        .unwrap()
        .success());
    while running(pid) {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(home.status("default")["state"], "stale");
    assert_ne!(home.start("default", &[])["pid"].as_u64(), Some(pid));

    other.kill().unwrap();
    other.wait().unwrap();
}

#[test]
fn names_and_failed_starts() {
    let home = Home::new("names");
    let a = home.start("a", &[]);
    let b = home.start("b", &[]);
    assert_ne!(a["ports"]["http"], b["ports"]["http"]);

    let taken = a["ports"]["http"].as_u64().unwrap().to_string();
    let out = home.run(&["start", "-d", "--name", "c", "--port", &taken]);
    assert_eq!(out.status.code(), Some(3), "{}", text(&out));
    assert!(text(&out).contains("cannot bind"), "{}", text(&out));
    assert!(!home.state_file("c", "instance.json").exists());

    let out = home.run(&["start", "-d", "--name", "../x", "--port", "0"]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));

    assert!(home.run(&["stop", "--name", "a"]).status.success());
    assert_eq!(home.status("b")["state"], "running");
}

#[test]
fn seed_and_reset_with_init() {
    let home = Home::new("seed");
    let init = home.dir.join("init");
    std::fs::create_dir_all(&init).unwrap();
    std::fs::write(
        init.join("10.seed.yaml"),
        "aws:\n  queues:\n    - from-init\n",
    )
    .unwrap();
    let marker = home.dir.join("hook-runs");
    std::fs::write(
        init.join("20.sh"),
        format!("echo run >> {}\n", marker.display()),
    )
    .unwrap();
    let seed = home.dir.join("start.seed.yaml");
    std::fs::write(&seed, "aws:\n  queues:\n    - from-file\n").unwrap();
    let st = home.start(
        "default",
        &[
            "--init-dir",
            init.to_str().unwrap(),
            "--seed-file",
            seed.to_str().unwrap(),
        ],
    );
    let port = st["ports"]["http"].as_u64().unwrap();
    let queues = |sandbox: &str| {
        let (status, body) = http(
            port,
            "POST",
            "/",
            &[
                ("x-amz-target", "AmazonSQS.ListQueues"),
                ("content-type", "application/x-amz-json-1.0"),
                ("x-mcle-sandbox", sandbox),
            ],
            "{}",
        );
        assert_eq!(status, 200, "{body}");
        let mut names: Vec<String> = body["QueueUrls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|u| u.as_str().unwrap().rsplit('/').next().unwrap().to_string())
            .collect();
        names.sort();
        names
    };
    let startup = ["from-file", "from-init"];
    assert_eq!(queues("default"), startup);

    let post = |path: &str, sandbox: &str, body: &str| {
        http(port, "POST", path, &[("x-mcle-sandbox", sandbox)], body)
    };
    let (status, body) = post("/_mcle/seed", "one", "aws:\n  queues:\n    - posted\n");
    assert_eq!(status, 200, "{body}");
    assert_eq!(queues("one"), ["posted"]);
    assert_eq!(queues("default"), startup);
    assert_eq!(
        post("/_mcle/seed", "one", r#"{"gcp": {"tables": []}}"#).0,
        400
    );

    // One sandbox: declarative seeds only, scripts reported as skipped.
    let (status, body) = post("/_mcle/reset?init=1", "one", "");
    assert_eq!(status, 200, "{body}");
    assert!(body["init"]["skipped"][0]
        .as_str()
        .unwrap()
        .ends_with("20.sh"));
    assert_eq!(queues("one"), startup);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "run\n");

    // Everything: the startup hooks run again.
    post("/_mcle/seed", "default", "aws:\n  queues:\n    - extra\n");
    let (status, body) = http(port, "POST", "/_mcle/reset?init=1", &[], "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(queues("default"), startup);
    assert_eq!(queues("one"), Vec::<String>::new());
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "run\nrun\n");

    let out = home.run(&["inspect", "requests", "--service", "sqs"]);
    assert!(text(&out).contains("aws/sqs CreateQueue"), "{}", text(&out));
    let out = home.run(&["inspect", "mailbox", "--json"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "[]");
}

#[test]
fn services_and_doctor() {
    let home = Home::new("misc");
    let out = home.run(&["services", "aws/sqs", "--json"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc[0]["service"], "sqs");
    assert!(doc[0]["ops"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["name"] == "SendMessage" && o["level"] == "L2"));
    assert_eq!(home.run(&["services", "aws/nope"]).status.code(), Some(2));
    let out = home
        .cmd(&["doctor"])
        .env("HTTP_PROXY", "http://proxy.invalid:1")
        .env("NO_PROXY", "example.com")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("fix: export NO_PROXY"),
        "{}",
        text(&out)
    );
}
