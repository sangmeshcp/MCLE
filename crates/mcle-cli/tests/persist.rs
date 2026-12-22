//! `--state-dir` across restarts and `kill -9`, and named snapshots.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const RG: &str = "/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups";
const INTERVAL_MS: &str = "100";

fn mcle(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_mcle"));
    c.env("XDG_DATA_HOME", home)
        .env("NO_PROXY", "localhost,127.0.0.1")
        .env_remove("MCLE_ENDPOINT")
        .env_remove("MCLE_PORT")
        .env_remove("MCLE_STATE_DIR")
        .env_remove("MCLE_SANDBOX");
    c
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

struct Tmp(PathBuf);

impl Tmp {
    fn new(test: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("mcle-persist-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A foreground instance on free ports, killed with SIGKILL when dropped.
struct Server {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Server {
    fn command(home: &Path, extra: &[&str]) -> Command {
        let mut c = mcle(home);
        c.args(["start", "--port", "0", "--no-kafka", "--no-amqp"])
            .args([
                "--no-registry",
                "--no-dns",
                "--state-interval-ms",
                INTERVAL_MS,
            ])
            .arg("--state-dir")
            .arg(home.join("state"))
            .args(extra);
        c
    }

    fn start(home: &Path, extra: &[&str]) -> Server {
        let (ports, log) = (home.join("ports.json"), home.join("server.log"));
        let _ = std::fs::remove_file(&ports);
        let out = std::fs::File::create(&log).unwrap();
        let mut child = Server::command(home, extra)
            .arg("--port-file")
            .arg(&ports)
            .stdin(Stdio::null())
            .stdout(out.try_clone().unwrap())
            .stderr(out)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let port = std::fs::read(&ports)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .and_then(|v| v["http"].as_u64());
            if let Some(port) = port {
                let server = Server {
                    child,
                    port: port as u16,
                    log,
                };
                server.ready();
                return server;
            }
            let exited = child.try_wait().unwrap();
            assert!(
                exited.is_none() && Instant::now() < deadline,
                "not started: {}",
                std::fs::read_to_string(&log).unwrap_or_default()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Past the startup hooks: the port file is written before seeds run.
    fn ready(&self) {
        let log = || std::fs::read_to_string(&self.log).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(60);
        while !log().contains("listening on") {
            assert!(Instant::now() < deadline, "{}", log());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn call(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, Value) {
        http(self.port, method, path, headers, body).expect("request")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// SIGTERM, then waits for the final save.
    fn stop(mut self) {
        let pid = self.child.id().to_string();
        assert!(Command::new("kill").arg(&pid).status().unwrap().success());
        assert!(self.child.wait().unwrap().success(), "{}", self.log());
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Option<(u16, Value)> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    s.write_all(req.as_bytes()).ok()?;
    let mut resp = String::new();
    s.read_to_string(&mut resp).ok()?;
    let status = resp.split(' ').nth(1)?.parse().ok()?;
    let body = resp.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    Some((
        status,
        serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.into())),
    ))
}

const JSON: (&str, &str) = ("content-type", "application/json");
const AMZ_JSON: (&str, &str) = ("content-type", "application/x-amz-json-1.1");
const CLOUDS: [&str; 5] = ["aws", "azure", "gcp", "oci", "ibm"];

fn create(port: u16, cloud: &str, name: &str) -> bool {
    let body = |v: Value| v.to_string();
    let r = match cloud {
        "aws" => http(
            port,
            "POST",
            "/",
            &[("x-amz-target", "secretsmanager.CreateSecret"), AMZ_JSON],
            &body(json!({"Name": name, "SecretString": "v"})),
        ),
        "azure" => http(
            port,
            "PUT",
            &format!("{RG}/{name}?api-version=2022-09-01"),
            &[JSON],
            &body(json!({"location": "eastus"})),
        ),
        "gcp" => http(
            port,
            "POST",
            &format!("/v1/projects/p/secrets?secretId={name}"),
            &[JSON],
            &body(json!({"replication": {"automatic": {}}})),
        ),
        "oci" => http(
            port,
            "POST",
            "/n/mcle/b/",
            &[JSON],
            &body(json!({"name": name, "compartmentId": "ocid1.compartment.oc1..x"})),
        ),
        _ => http(
            port,
            "POST",
            "/v2/resource_instances",
            &[JSON],
            &body(
                json!({"name": name, "target": "us-south", "resource_group": "default",
                "resource_plan_id": "744bfc56-d12c-4866-88d5-dac9139e0e5d"}),
            ),
        ),
    };
    r.is_some_and(|(status, _)| (200..300).contains(&status))
}

fn exists(port: u16, cloud: &str, name: &str) -> bool {
    let get = |path: String| http(port, "GET", &path, &[], "").expect("read");
    match cloud {
        "aws" => {
            let h = [("x-amz-target", "secretsmanager.DescribeSecret"), AMZ_JSON];
            let body = json!({"SecretId": name}).to_string();
            http(port, "POST", "/", &h, &body).expect("read").0 == 200
        }
        "azure" => get(format!("{RG}/{name}?api-version=2022-09-01")).0 == 200,
        "gcp" => get(format!("/v1/projects/p/secrets/{name}")).0 == 200,
        "oci" => get(format!("/n/mcle/b/{name}/")).0 == 200,
        _ => get(format!("/v2/resource_instances?name={name}")).1["resources"]
            .as_array()
            .is_some_and(|r| r.iter().any(|x| x["name"] == name)),
    }
}

#[test]
fn kill_9_under_write_load_loses_at_most_the_last_interval() {
    let t = Tmp::new("kill");
    // Generous next to the 100 ms interval, for a loaded machine.
    let slack = Duration::from_millis(1000);
    let mut durable: Vec<(&str, String)> = Vec::new();
    for round in 0..8u64 {
        let server = Server::start(&t.0, &[]);
        assert!(!server.log().contains("WARNING"), "{}", server.log());
        for (cloud, name) in &durable {
            assert!(exists(server.port, cloud, name), "lost {cloud} {name}");
        }
        let acked = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (port, a, d) = (server.port, acked.clone(), done.clone());
        let writer = std::thread::spawn(move || {
            for i in 0.. {
                if d.load(Ordering::SeqCst) {
                    break;
                }
                let cloud = CLOUDS[i % CLOUDS.len()];
                let name = format!("r{round}-{i}");
                if create(port, cloud, &name) {
                    a.lock().unwrap().push((cloud, name, Instant::now()));
                } else {
                    assert!(d.load(Ordering::SeqCst), "{cloud} create failed");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        std::thread::sleep(Duration::from_millis(1400 + round * 137 % 700));
        let killed = Instant::now();
        // Set first: requests in flight fail once the process dies, while it is still writing.
        done.store(true, Ordering::SeqCst);
        drop(server);
        writer.join().unwrap();
        let old: Vec<(&str, String)> = acked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, at)| killed.duration_since(*at) > slack)
            .map(|(c, n, _)| (*c, n.clone()))
            .collect();
        assert!(old.len() >= CLOUDS.len(), "only {} old writes", old.len());
        durable.extend(old);
    }
    let server = Server::start(&t.0, &[]);
    for (cloud, name) in &durable {
        assert!(exists(server.port, cloud, name), "lost {cloud} {name}");
    }
}

#[test]
fn state_survives_restarts_and_seeds_are_not_rerun() {
    let t = Tmp::new("seed");
    let seed = t.0.join("mcle.seed.yaml");
    std::fs::write(
        &seed,
        "aws:\n  secrets:\n    - name: seeded\n      value: v\n",
    )
    .unwrap();
    let args = ["--seed-file", seed.to_str().unwrap()];
    let h = [("x-amz-target", "secretsmanager.DeleteSecret"), AMZ_JSON];
    let delete = r#"{"SecretId":"seeded","ForceDeleteWithoutRecovery":true}"#;

    let server = Server::start(&t.0, &args);
    assert!(exists(server.port, "aws", "seeded"));
    assert!(create(server.port, "gcp", "mine"));
    assert_eq!(server.call("POST", "/", &h, delete).0, 200);
    server.stop();

    let server = Server::start(&t.0, &args);
    assert!(server.log().contains("state restored"), "{}", server.log());
    assert!(!exists(server.port, "aws", "seeded"));
    assert!(exists(server.port, "gcp", "mine"));
    // Asking for the hooks still runs them.
    assert_eq!(server.call("POST", "/_mcle/reset?init=1", &[], "").0, 200);
    assert!(exists(server.port, "aws", "seeded"));
    assert_eq!(server.call("POST", "/", &h, delete).0, 200);
    server.stop();

    let server = Server::start(&t.0, &[args[0], args[1], "--init-on-restore"]);
    assert!(exists(server.port, "aws", "seeded"));
    // A reset is saved, and an empty restored state is seeded like a new one.
    assert_eq!(server.call("POST", "/_mcle/reset", &[], "").0, 200);
    server.stop();
    let server = Server::start(&t.0, &args);
    assert!(!exists(server.port, "gcp", "mine"));
    assert!(exists(server.port, "aws", "seeded"));
}

#[test]
fn restored_state_does_not_reissue_ids_and_keeps_sandboxes() {
    let t = Tmp::new("ids");
    let allocate = |s: &Server| {
        let key = json!({"keys": [{"path": [{"kind": "K"}]}]}).to_string();
        let (status, v) = s.call("POST", "/v1/projects/p:allocateIds", &[JSON], &key);
        assert_eq!(status, 200, "{v}");
        v["keys"][0]["path"][0]["id"].as_str().unwrap().to_string()
    };
    let secret = |s: &Server, name: &str| {
        let h = [("x-amz-target", "secretsmanager.CreateSecret"), AMZ_JSON];
        let body = json!({"Name": name, "SecretString": "v"}).to_string();
        let (_, v) = s.call("POST", "/", &h, &body);
        (
            v["ARN"]
                .as_str()
                .unwrap()
                .rsplit('-')
                .next()
                .unwrap()
                .to_string(),
            v["VersionId"].as_str().unwrap().to_string(),
        )
    };

    let server = Server::start(&t.0, &["--clock", "fixed:2024-01-01T00:00:00Z"]);
    let (first_id, first) = (allocate(&server), secret(&server, "a"));
    let (status, sb) = server.call("POST", "/_mcle/sandboxes", &[], r#"{"id":"t1"}"#);
    assert_eq!(status, 201, "{sb}");
    server.call("POST", "/_mcle/clock/advance", &[], r#"{"ms":3600000}"#);
    let advanced = server
        .call("POST", "/_mcle/clock/advance", &[], r#"{"ms":0}"#)
        .1;
    std::thread::sleep(Duration::from_millis(500));
    drop(server);

    let server = Server::start(&t.0, &["--clock", "fixed:2024-01-01T00:00:00Z"]);
    assert_ne!(allocate(&server), first_id);
    let again = secret(&server, "b");
    assert_ne!(again.0, first.0);
    assert_ne!(again.1, first.1);
    assert_eq!(
        server.call("GET", "/_mcle/sandboxes", &[], "").1[0]["id"],
        "t1"
    );
    let now = server
        .call("POST", "/_mcle/clock/advance", &[], r#"{"ms":0}"#)
        .1;
    assert_eq!(now, advanced);
}

#[test]
fn a_restored_cloud_task_is_dispatched_once_the_service_is_called() {
    let t = Tmp::new("tasks");
    let target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    target.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", target.local_addr().unwrap());
    let queues = "/v2/projects/p/locations/us-central1/queues";
    let queue = "projects/p/locations/us-central1/queues/q";

    let server = Server::start(&t.0, &[]);
    let post = |s: &Server, path: &str, body: Value| {
        let (status, v) = s.call("POST", path, &[JSON], &body.to_string());
        assert_eq!(status, 200, "{path}: {v}");
    };
    post(&server, queues, json!({"name": queue}));
    post(&server, &format!("/v2/{queue}:pause"), json!({}));
    let task = json!({"task": {"httpRequest": {"url": url}}});
    post(&server, &format!("/v2/{queue}/tasks"), task);
    server.stop();

    let server = Server::start(&t.0, &[]);
    post(&server, &format!("/v2/{queue}:resume"), json!({}));
    let (status, v) = server.call("GET", &format!("/v2/{queue}"), &[], "");
    assert_eq!(status, 200, "{v}");
    let deadline = Instant::now() + Duration::from_secs(20);
    while target.accept().is_err() {
        assert!(
            Instant::now() < deadline,
            "not dispatched: {}",
            server.log()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn one_instance_per_directory_private_files_and_no_idle_writes() {
    let t = Tmp::new("lock");
    let dir = t.0.join("state");
    let server = Server::start(&t.0, &[]);
    assert!(!dir.join("state.json").exists());
    let out = Server::command(&t.0, &[]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        text(&out).contains("another mcle instance"),
        "{}",
        text(&out)
    );

    assert!(create(server.port, "aws", "one"));
    std::thread::sleep(Duration::from_millis(600));
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("state.json")), 0o600);
    let before = std::fs::metadata(dir.join("state.json")).unwrap();
    // Reads and rejected writes change nothing.
    assert!(exists(server.port, "aws", "one"));
    assert!(!create(server.port, "aws", "one"));
    std::thread::sleep(Duration::from_millis(600));
    let after = std::fs::metadata(dir.join("state.json")).unwrap();
    assert_eq!(
        (before.ino(), before.mtime_nsec()),
        (after.ino(), after.mtime_nsec())
    );

    // A killed holder leaves no stuck lock.
    drop(server);
    let server = Server::start(&t.0, &[]);
    assert!(exists(server.port, "aws", "one"));
}

#[test]
fn a_damaged_newest_file_falls_back_to_the_previous_one() {
    let t = Tmp::new("damage");
    let file = t.0.join("state/state.json");
    let server = Server::start(&t.0, &[]);
    assert!(create(server.port, "aws", "first"));
    std::thread::sleep(Duration::from_millis(600));
    assert!(create(server.port, "aws", "second"));
    server.stop();
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, &good[..good.len() / 2]).unwrap();

    let server = Server::start(&t.0, &[]);
    assert!(server.log().contains("WARNING"), "{}", server.log());
    assert!(exists(server.port, "aws", "first"));
    assert!(!exists(server.port, "aws", "second"));
    server.stop();
    assert!(t.0.join("state/state.json.corrupt").exists());

    // Nothing readable: refuse to start rather than overwrite.
    std::fs::write(&file, "{").unwrap();
    std::fs::write(t.0.join("state/state.json.prev"), "{").unwrap();
    let out = Server::command(&t.0, &[]).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{");
}

#[test]
fn background_instance_and_named_snapshots() {
    let t = Tmp::new("named");
    let run = |args: &[&str]| mcle(&t.0).args(args).output().unwrap();
    let ok = |args: &[&str]| {
        let out = run(args);
        assert!(out.status.success(), "{args:?}: {}", text(&out));
        text(&out)
    };
    let state = t.0.join("state");
    let state = state.to_str().unwrap();
    let start = || {
        ok(&["start", "-d", "--port", "0", "--state-dir", state]);
        let v: Value = serde_json::from_str(&ok(&["status", "--json"])).unwrap();
        v["ports"]["http"].as_u64().unwrap() as u16
    };

    assert_eq!(ok(&["state", "list"]), "");
    let port = start();
    assert!(create(port, "aws", "kept"));
    ok(&["state", "save", "base"]);
    assert!(create(port, "aws", "later"));
    ok(&["stop"]);

    let port = start();
    assert!(exists(port, "aws", "kept") && exists(port, "aws", "later"));
    ok(&["state", "load", "base"]);
    assert!(exists(port, "aws", "kept") && !exists(port, "aws", "later"));
    ok(&["stop"]);
    let port = start();
    assert!(!exists(port, "aws", "later"), "the load was not saved");
    ok(&["stop"]);

    assert!(ok(&["state", "list"]).starts_with("base\t"));
    let snapshot = t.0.join("mcle/snapshots/base.json");
    let mode = std::fs::metadata(&snapshot).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    for bad in ["../x", ".x", "a/b"] {
        let out = run(&["state", "save", bad]);
        assert!(text(&out).contains("bad snapshot name"), "{}", text(&out));
        assert!(!out.status.success());
    }
    assert!(!run(&["state", "load", "nope"]).status.success());
}

#[test]
fn without_the_option_nothing_is_written() {
    let t = Tmp::new("off");
    let out = mcle(&t.0)
        .args(["run", "--state-interval-ms", INTERVAL_MS, "--", "true"])
        .current_dir(&t.0)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!t.0.join("state").exists());
    assert!(!t.0.join("mcle/snapshots").exists());
}
