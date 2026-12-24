//! `--state-dir` across restarts and `kill -9`, and named snapshots.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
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
        "{method} {path} HTTP/1.1\r\nconnection: close\r\ncontent-length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(k, _)| *k == "host") {
        req.push_str("host: localhost\r\n");
    }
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

/// Records in `saves` when `state.json` is replaced. Each entry is the last time the old file
/// was seen, so the replacement happened after it.
fn watch_saves(
    file: PathBuf,
    done: Arc<AtomicBool>,
    saves: Arc<Mutex<Vec<Instant>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let inode = || std::fs::metadata(&file).map(|m| m.ino()).ok();
        let (mut at, mut seen) = (Instant::now(), inode());
        while !done.load(Ordering::SeqCst) {
            let (now, id) = (Instant::now(), inode());
            if id != seen {
                saves.lock().unwrap().push(at);
                seen = id;
            }
            at = now;
            std::thread::sleep(Duration::from_millis(2));
        }
    })
}

/// Saves do not overlap, so of two that finish after a write, the second also began after it.
#[test]
fn kill_9_under_write_load_keeps_what_a_finished_save_covers() {
    let t = Tmp::new("kill");
    let mut durable: Vec<(&str, String)> = Vec::new();
    for round in 0..8u64 {
        let server = Server::start(&t.0, &[]);
        assert!(!server.log().contains("WARNING"), "{}", server.log());
        for (cloud, name) in &durable {
            assert!(exists(server.port, cloud, name), "lost {cloud} {name}");
        }
        let acked = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let saves = Arc::new(Mutex::new(Vec::new()));
        let watcher = watch_saves(t.0.join("state/state.json"), done.clone(), saves.clone());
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
        let deadline = Instant::now() + Duration::from_secs(60);
        while saves.lock().unwrap().len() < 3 {
            assert!(Instant::now() < deadline, "too few saves: {}", server.log());
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(400 + round * 137 % 700));
        // Set first: requests in flight fail once the process dies, while it is still writing.
        done.store(true, Ordering::SeqCst);
        drop(server);
        writer.join().unwrap();
        watcher.join().unwrap();
        let saves = saves.lock().unwrap();
        let covered = saves[saves.len() - 2];
        let kept: Vec<(&str, String)> = acked
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, _, at)| *at <= covered)
            .map(|(c, n, _)| (*c, n.clone()))
            .collect();
        assert!(kept.len() >= CLOUDS.len(), "only {} writes", kept.len());
        durable.extend(kept);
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

/// An HTTP target that holds every request unanswered until told to answer.
struct Sink {
    url: String,
    /// 0 holds requests; anything else is the status answered.
    answer: Arc<AtomicU16>,
    hits: Arc<Mutex<Vec<(u16, String)>>>,
}

impl Sink {
    fn new(answer: u16) -> Sink {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let answer = Arc::new(AtomicU16::new(answer));
        let hits = Arc::new(Mutex::new(Vec::new()));
        let (a, h) = (answer.clone(), hits.clone());
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 4096];
                let Ok(n @ 1..) = stream.read(&mut buf) else {
                    continue;
                };
                let status = a.load(Ordering::SeqCst);
                let head = String::from_utf8_lossy(&buf[..n]).into_owned();
                h.lock().unwrap().push((status, head));
                if status == 0 {
                    held.push(stream);
                } else {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                }
            }
        });
        Sink { url, answer, hits }
    }

    fn answer(&self, status: u16) {
        self.answer.store(status, Ordering::SeqCst);
    }

    /// Requests received while answering `status`.
    fn count(&self, status: u16) -> usize {
        let hits = self.hits.lock().unwrap();
        hits.iter().filter(|h| h.0 == status).count()
    }

    fn wait(&self, status: u16, server: &Server) {
        let deadline = Instant::now() + Duration::from_secs(40);
        while self.count(status) == 0 {
            assert!(
                Instant::now() < deadline,
                "nothing arrived: {}",
                server.log()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn ok(server: &Server, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Value {
    let (status, v) = server.call(method, path, headers, body);
    assert!(
        (200..300).contains(&status),
        "{method} {path}: {status} {v}"
    );
    v
}

fn send_json(server: &Server, method: &str, path: &str, body: Value) -> Value {
    ok(server, method, path, &[JSON], &body.to_string())
}

/// `start` leaves work waiting on the sink. After a restart it has to reach the sink again
/// with no request made to the emulator.
/// Returns the restarted server and what the sink saw.
fn resumes(name: &str, start: impl FnOnce(&Server, &str)) -> (Sink, Server) {
    let t = Tmp::new(name);
    let sink = Sink::new(0);
    let server = Server::start(&t.0, &[]);
    start(&server, &sink.url);
    sink.wait(0, &server);
    server.stop();

    sink.answer(200);
    let server = Server::start(&t.0, &[]);
    sink.wait(200, &server);
    (sink, server)
}

const QUEUES: &str = "/v2/projects/p/locations/us-central1/queues";
const QUEUE: &str = "projects/p/locations/us-central1/queues/q";

fn create_task(server: &Server, url: &str, delay: Option<Duration>) {
    send_json(server, "POST", QUEUES, json!({"name": QUEUE}));
    let mut task = json!({"httpRequest": {"url": url}});
    if let Some(d) = delay {
        let at = time::OffsetDateTime::now_utc() + d;
        task["scheduleTime"] = json!(at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap());
    }
    let path = format!("/v2/{QUEUE}/tasks");
    send_json(server, "POST", &path, json!({"task": task}));
}

#[test]
fn a_cloud_task_is_dispatched_after_a_restart() {
    resumes("tasks", |s, url| create_task(s, url, None));
}

#[test]
fn a_pubsub_push_is_delivered_after_a_restart() {
    resumes("pubsub", |s, url| {
        send_json(s, "PUT", "/v1/projects/p/topics/t", json!({}));
        let sub = json!({"topic": "projects/p/topics/t", "pushConfig": {"pushEndpoint": url}});
        send_json(s, "PUT", "/v1/projects/p/subscriptions/s", sub);
        let message = json!({"messages": [{"data": "aGk="}]});
        send_json(s, "POST", "/v1/projects/p/topics/t:publish", message);
    });
}

#[test]
fn an_sns_delivery_is_made_after_a_restart() {
    resumes("sns", |s, url| {
        let auth = "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/sns/aws4_request, \
                    SignedHeaders=host, Signature=0";
        let call = |form: String| {
            let h = [
                ("authorization", auth),
                ("content-type", "application/x-www-form-urlencoded"),
            ];
            ok(s, "POST", "/", &h, &form);
        };
        call("Action=CreateTopic&Version=2010-03-31&Name=t".into());
        call(format!(
            "Action=Subscribe&Version=2010-03-31&Protocol=http\
             &TopicArn=arn:aws:sns:us-east-1:000000000000:t&Endpoint={url}"
        ));
    });
}

#[test]
fn an_ons_delivery_is_made_after_a_restart() {
    resumes("ons", |s, url| {
        let compartment = "ocid1.compartment.oc1..x";
        let topic = json!({"name": "t", "compartmentId": compartment});
        let host = ("host", "notification.us-ashburn-1.oraclecloud.com");
        let post = |path: &str, body: Value| ok(s, "POST", path, &[JSON, host], &body.to_string());
        let topic = post("/20181201/topics", topic);
        let id = topic["topicId"].as_str().unwrap();
        let sub = json!({"topicId": id, "compartmentId": compartment,
                         "protocol": "CUSTOM_HTTPS", "endpoint": url});
        post("/20181201/subscriptions", sub);
        let path = format!("/20181201/topics/{id}/messages");
        post(&path, json!({"body": "hi"}));
    });
}

#[test]
fn an_event_notifications_webhook_is_called_after_a_restart() {
    resumes("en", |s, url| {
        let instance = json!({"name": "en", "target": "us-south", "resource_group": "default",
                              "resource_plan_id": "event-notifications-standard"});
        let guid = send_json(s, "POST", "/v2/resource_instances", instance);
        let guid = guid["guid"].as_str().unwrap();
        let base = format!("/event-notifications/v1/instances/{guid}/destinations");
        let host = ("host", "us-south.event-notifications.cloud.ibm.com");
        let dest = json!({"name": "hook", "type": "webhook",
                          "config": {"params": {"url": url, "verb": "post"}}});
        let dest = ok(s, "POST", &base, &[JSON, host], &dest.to_string());
        let id = dest["id"].as_str().unwrap();
        ok(s, "POST", &format!("{base}/{id}/test"), &[JSON, host], "{}");
    });
}

#[test]
fn an_event_grid_webhook_is_called_after_a_restart() {
    resumes("eventgrid", |s, url| {
        let topic = format!("{RG}/rg/providers/Microsoft.EventGrid/topics/t");
        let api = "api-version=2022-06-15";
        send_json(
            s,
            "PUT",
            &format!("{RG}/rg?api-version=2022-09-01"),
            json!({"location": "eastus"}),
        );
        send_json(
            s,
            "PUT",
            &format!("{topic}?{api}"),
            json!({"location": "eastus"}),
        );
        let sub = json!({"properties": {"destination":
            {"endpointType": "WebHook", "properties": {"endpointUrl": url}}}});
        send_json(
            s,
            "PUT",
            &format!("{topic}/eventSubscriptions/s?{api}"),
            sub,
        );
        let events = json!([{"id": "1", "subject": "a", "eventType": "x", "dataVersion": "1",
                             "eventTime": "2026-01-01T00:00:00Z", "data": {}}]);
        let host = ("host", "t.eastus-1.eventgrid.azure.net");
        ok(
            s,
            "POST",
            "/api/events",
            &[JSON, host, ("aeg-sas-key", "k")],
            &events.to_string(),
        );
    });
}

#[test]
fn a_lambda_event_source_mapping_is_polled_after_a_restart() {
    let (sink, server) = resumes("esm", |s, url| {
        let sqs = |op: &str, body: Value| {
            let target = format!("AmazonSQS.{op}");
            let h = [
                ("x-amz-target", target.as_str()),
                ("content-type", "application/x-amz-json-1.0"),
            ];
            ok(s, "POST", "/", &h, &body.to_string())
        };
        let queue = sqs(
            "CreateQueue",
            json!({"QueueName": "q", "Attributes": {"VisibilityTimeout": "1"}}),
        );
        // Proxy settings of the machine running the tests must not reach the sink.
        let source = format!(
            "import os, urllib.request as r\n\
             def handler(e, c):\n    \
             port = os.environ['AWS_ENDPOINT_URL'].rsplit(':', 1)[1]\n    \
             r.build_opener(r.ProxyHandler({{}})).open('{url}/' + port, b'x', timeout=60)\n"
        );
        let zip = mcle_runtime::zip::stored(&[("app.py", source.as_bytes())]);
        let auth = "AWS4-HMAC-SHA256 Credential=test/20260101/us-east-1/lambda/aws4_request, \
                    SignedHeaders=host, Signature=0";
        let lambda = |path: &str, body: Value| {
            let h = [("authorization", auth), JSON];
            ok(s, "POST", path, &h, &body.to_string())
        };
        lambda(
            "/2015-03-31/functions",
            json!({"FunctionName": "f", "Runtime": "python3.12", "Handler": "app.handler",
                   "Timeout": 90, "Role": "arn:aws:iam::000000000000:role/r",
                   "Code": {"ZipFile": base64::engine::general_purpose::STANDARD.encode(zip)}}),
        );
        lambda(
            "/2015-03-31/event-source-mappings",
            json!({"FunctionName": "f",
                   "EventSourceArn": "arn:aws:sqs:us-east-1:000000000000:q"}),
        );
        sqs(
            "SendMessage",
            json!({"QueueUrl": queue["QueueUrl"], "MessageBody": "m"}),
        );
    });
    // The function is pointed at the instance that runs it, not the one that made the mapping.
    let line = format!("POST /{} ", server.port);
    let hits = sink.hits.lock().unwrap();
    assert!(
        hits.iter().any(|h| h.0 == 200 && h.1.starts_with(&line)),
        "{hits:?}"
    );
}

const WORKFLOWS: &str = "/v1/projects/p/locations/us-central1/workflows";

fn call_from_a_workflow(server: &Server, url: &str) {
    let source = format!(
        "main:\n  steps:\n    - call:\n        call: http.post\n        args:\n          url: {url}\n"
    );
    let path = format!("{WORKFLOWS}?workflowId=w");
    send_json(server, "POST", &path, json!({"sourceContents": source}));
    let path = format!("{WORKFLOWS}/w/executions");
    send_json(server, "POST", &path, json!({}));
}

#[test]
fn a_workflow_call_is_made_again_after_a_restart() {
    resumes("workflow", call_from_a_workflow);
}

#[test]
fn a_workflow_call_is_made_again_when_its_state_is_loaded() {
    let t = Tmp::new("reloaded");
    let sink = Sink::new(0);
    let server = Server::start(&t.0, &[]);
    call_from_a_workflow(&server, &sink.url);
    sink.wait(0, &server);
    let state = export(&server);
    sink.answer(200);
    // The call in flight belonged to the state this replaces.
    import(&server, &state);
    sink.wait(200, &server);
}

fn query(server: &Server, service: &str, params: &[(&str, &str)]) -> Value {
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential=test/20240101/us-east-1/{service}/aws4_request, \
         SignedHeaders=host, Signature=0"
    );
    let body: Vec<String> = params
        .iter()
        .map(|(k, v)| {
            let v: String = v.bytes().map(|b| format!("%{b:02X}")).collect();
            format!("{k}={v}")
        })
        .collect();
    let headers = [
        ("content-type", "application/x-www-form-urlencoded"),
        ("authorization", auth.as_str()),
    ];
    ok(server, "POST", "/", &headers, &body.join("&"))
}

fn queues(server: &Server) -> usize {
    let headers = [
        ("content-type", "application/x-amz-json-1.0"),
        ("x-amz-target", "AmazonSQS.ListQueues"),
    ];
    let listed = ok(server, "POST", "/", &headers, "{}");
    listed["QueueUrls"].as_array().map_or(0, Vec::len)
}

fn until(server: &Server, what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done() {
        assert!(Instant::now() < deadline, "{what}: {}", server.log());
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_stack_operation_carries_on_after_a_restart() {
    let t = Tmp::new("stack");
    let server = Server::start(&t.0, &[]);
    query(&server, "sns", &[("Action", "CreateTopic"), ("Name", "t")]);
    // Nobody answers the custom resource, so the stack rolls back when it times out.
    let template = json!({"Resources": {
        "Q": {"Type": "AWS::SQS::Queue"},
        "C": {"Type": "Custom::Never", "DependsOn": "Q", "Properties": {
            "ServiceToken": "arn:aws:sns:us-east-1:000000000000:t", "ServiceTimeout": "3"}}
    }});
    query(
        &server,
        "cloudformation",
        &[
            ("Action", "CreateStack"),
            ("StackName", "s"),
            ("TemplateBody", &template.to_string()),
        ],
    );
    until(&server, "no queue", || queues(&server) == 1);
    server.stop();

    // No request reaches CloudFormation from here on.
    let server = Server::start(&t.0, &[]);
    until(&server, "not rolled back", || queues(&server) == 0);
}

fn export(server: &Server) -> String {
    let v = ok(server, "GET", "/_mcle/state/export", &[], "");
    v.to_string()
}

fn import(server: &Server, state: &str) {
    ok(server, "POST", "/_mcle/state/import", &[JSON], state);
}

#[test]
fn loading_state_twice_dispatches_a_task_once() {
    let t = Tmp::new("twice");
    let sink = Sink::new(200);
    let server = Server::start(&t.0, &[]);
    create_task(&server, &sink.url, Some(Duration::from_secs(3)));
    let state = export(&server);
    import(&server, &state);
    import(&server, &state);
    sink.wait(200, &server);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(sink.count(200), 1, "{}", server.log());
}

#[test]
fn work_of_replaced_state_stops() {
    let t = Tmp::new("replaced");
    let sink = Sink::new(500);
    let server = Server::start(&t.0, &[]);
    let empty = export(&server);
    send_json(&server, "PUT", "/v1/projects/p/topics/t", json!({}));
    let sub = json!({"topic": "projects/p/topics/t", "pushConfig": {"pushEndpoint": sink.url},
                     "retryPolicy": {"minimumBackoff": "5s"}});
    send_json(&server, "PUT", "/v1/projects/p/subscriptions/s", sub);
    let message = json!({"messages": [{"data": "aGk="}]});
    send_json(&server, "POST", "/v1/projects/p/topics/t:publish", message);
    sink.wait(500, &server);
    import(&server, &empty);
    let seen = sink.count(500);
    // Past the retries that were still to come, at 0.5 and 1 seconds.
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(sink.count(500), seen, "{}", server.log());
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
