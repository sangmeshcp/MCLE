//! Function containers against a stand-in CLI (`fake_cli.py`): no container engine is needed.
//! What a real engine does with these arguments is covered by the Docker CI job only.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use bytes::Bytes;
use mcle_runtime::{
    container, zip, Flavor, FunctionImage, Functions, ImageProtocol, Invocation, Outcome,
};
use mcle_sdk::traits::{ImageRef, RegistryAuth};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Fake {
    dir: PathBuf,
}

impl Fake {
    fn new() -> Fake {
        let dir = container::scratch("mcle-fake-cli").unwrap();
        let cli = dir.join("docker");
        // A copy could fail to run with "Text file busy": another test may start a process
        // while the copy is open for writing.
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_cli.py");
        std::os::unix::fs::symlink(script, &cli).unwrap();
        Fake { dir }
    }

    fn functions(&self, extra: &[(&str, &str)]) -> Functions {
        let cli = self.dir.join("docker").display().to_string();
        Functions::from_env(|k| {
            if k == "MCLE_SIDECARS" {
                return Some(cli.clone());
            }
            let set = extra.iter().find(|(n, _)| *n == k);
            set.map(|(_, v)| v.to_string())
        })
        .unwrap()
    }

    fn set(&self, name: &str, content: &str) {
        std::fs::write(self.dir.join(name), content).unwrap();
    }

    fn records(&self, field: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v.get(field).cloned())
            .collect()
    }

    /// The command lines, one string of space-separated arguments each.
    fn calls(&self, start: &str) -> Vec<String> {
        self.records("argv")
            .iter()
            .map(|a| {
                let words: Vec<&str> = a
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .collect();
                words.join(" ")
            })
            .filter(|l| l.starts_with(start))
            .collect()
    }

    async fn wait_calls(&self, start: &str, n: usize) -> Vec<String> {
        for _ in 0..200 {
            let calls = self.calls(start);
            if calls.len() >= n {
                return calls;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("{:?}", self.calls(""));
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn image(function: &str, reference: &str) -> Invocation {
    Invocation {
        function: format!("default|{function}"),
        arn: function.into(),
        request_id: "11111111-2222-4333-8444-555555555555".into(),
        runtime: "image".into(),
        timeout: Duration::from_secs(20),
        payload: Bytes::from_static(b"{}"),
        memory_mb: 256,
        image: Some(FunctionImage {
            image: ImageRef {
                reference: reference.into(),
                auth: None,
            },
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn zipped(runtime: &str, handler: &str) -> Invocation {
    Invocation {
        function: format!("default|{runtime}"),
        runtime: runtime.into(),
        handler: handler.into(),
        code: Bytes::from(zip::stored(&[("bootstrap", b"#!/bin/sh\n")])),
        image: None,
        ..image(runtime, "")
    }
}

fn ok(o: &Outcome) -> Value {
    assert_eq!(o.error, None, "{:?}\n{}", o.payload, o.logs);
    serde_json::from_slice(&o.payload).unwrap()
}

fn message(o: &Outcome) -> String {
    let v: Value = serde_json::from_slice(&o.payload).unwrap();
    v["errorMessage"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn a_start_that_fails_leaves_no_container() {
    let fake = Fake::new();
    let f = fake.functions(&[]);
    let out = f.invoke(&image("f", "noentry:1")).await;
    assert!(out.error.is_some());
    assert_eq!(fake.calls("rm"), ["rm -f -v cfailed"]);
}

#[tokio::test]
async fn an_image_runs_hardened_with_no_value_on_the_command_line() {
    let fake = Fake::new();
    let functions = fake.functions(&[]);
    let mut inv = image("f", "public.ecr.aws/x/y:1");
    inv.env.insert("SECRET".into(), "s3cr3t value".into());
    inv.env.insert("DOCKER_HOST".into(), "tcp://evil:1".into());
    let i = inv.image.as_mut().unwrap();
    i.entrypoint = vec!["/entry".into(), "--privileged".into()];
    i.command = vec!["-v".into(), "/:/host".into()];
    let out = ok(&functions.invoke(&inv).await);
    assert_eq!(out["env"]["SECRET"], "s3cr3t value");
    assert_eq!(out["args"], json!(["--privileged", "-v", "/:/host"]));
    ok(&functions.invoke(&inv).await);

    let runs = fake.calls("run ");
    assert_eq!(runs.len(), 1, "a warm container is reused: {runs:?}");
    for want in [
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--memory=256m",
        "--cpus=1",
        "--pids-limit=1024",
        "--pull=never",
        "--entrypoint=/entry",
        "--network=mcle-fn-",
        "--label mcle.sidecar=1",
        "--label mcle.owner=",
    ] {
        assert!(runs[0].contains(want), "{want}: {}", runs[0]);
    }
    let before = runs[0].split("public.ecr.aws").next().unwrap();
    assert!(
        !before.contains("--privileged") && !before.contains("-v "),
        "{before}"
    );
    assert!(!runs[0].contains("docker.sock") && !runs[0].contains("--volume"));
    let all = fake.calls("").join("\n");
    assert!(!all.contains("s3cr3t") && !all.contains("evil"), "{all}");
    assert_eq!(fake.records("env_file_mode"), [json!(0o600)]);

    let create = fake.calls("network create");
    assert!(create[0].contains("--internal"), "{create:?}");
    assert!(create[0].contains("enable_icc=false"), "{create:?}");
    // The pull carries no credential of this machine's user.
    assert_eq!(fake.calls("pull "), ["pull public.ecr.aws/x/y:1"]);
    assert_eq!(fake.records("pull_config")[0]["auths"], json!({}));

    functions.shutdown().await;
    assert_eq!(fake.calls("rm -f -v").len(), 1);
    assert_eq!(fake.calls("network rm").len(), 1);
}

#[tokio::test]
async fn pull_policy_registry_credentials_and_egress() {
    let fake = Fake::new();
    let functions = fake.functions(&[("MCLE_IMAGE_PULL", "never"), ("MCLE_CONTAINER_EGRESS", "1")]);
    ok(&functions.invoke(&image("a", "local/app:1")).await);
    assert!(fake.calls("pull ").is_empty() && fake.calls("image ").is_empty());
    assert!(!fake.calls("network create")[0].contains("--internal"));

    // MCLE's own registry is local, so it is pulled from whatever the policy.
    let mut inv = image("b", "127.0.0.1:5000/repo:1");
    inv.image.as_mut().unwrap().image.auth = Some(RegistryAuth {
        username: "tok".into(),
        password: "tok".into(),
    });
    ok(&functions.invoke(&inv).await);
    assert_eq!(fake.calls("pull "), ["pull 127.0.0.1:5000/repo:1"]);
    let config = &fake.records("pull_config")[0];
    assert_eq!(config["auths"]["127.0.0.1:5000"]["auth"], "dG9rOnRvaw==");
    assert!(!fake.calls("").join("\n").contains("dG9rOnRvaw"));
    functions.shutdown().await;
}

#[tokio::test]
async fn nothing_runs_without_the_flag_and_no_value_becomes_an_option() {
    let off = Functions::from_env(|_| None).unwrap();
    let inv = image("f", "img:1");
    assert!(off.image_unavailable(&inv).unwrap().contains("--sidecars"));
    assert!(message(&off.invoke(&inv).await).contains("--sidecars"));

    let fake = Fake::new();
    let process = fake.functions(&[("MCLE_FUNCTIONS", "process")]);
    assert!(process
        .image_unavailable(&inv)
        .unwrap()
        .contains("--functions"));

    let functions = fake.functions(&[]);
    assert_eq!(functions.image_unavailable(&inv), None);
    for bad in ["--privileged", "-v=/:/host", "a b", "a\n--net=host"] {
        let out = functions.invoke(&image("f", bad)).await;
        assert!(message(&out).contains("not an image reference"), "{out:?}");
    }
    let mut multiline = image("f", "img:1");
    multiline.env.insert("A".into(), "1\nLD_PRELOAD=x".into());
    assert!(message(&functions.invoke(&multiline).await).contains("line break"));
    let mut name = image("f", "img:1");
    name.env.insert("--privileged".into(), "1".into());
    assert!(message(&functions.invoke(&name).await).contains("variable name"));
    assert!(fake.calls("run ").is_empty() && fake.calls("pull -").is_empty());
    functions.shutdown().await;
}

/// A gateway that answers every request with the path it was asked for.
async fn gateway() -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut b = [0u8; 1024];
                let n = s.read(&mut b).await.unwrap_or_default();
                let line = String::from_utf8_lossy(&b[..n]);
                let path = line.split_whitespace().nth(1).unwrap_or_default();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{path}",
                    path.len()
                );
                let _ = s.write_all(reply.as_bytes()).await;
            });
        }
    });
    addr
}

#[tokio::test]
async fn containers_reach_the_gateway_on_the_network_address() {
    let fake = Fake::new();
    let functions = fake.functions(&[]);
    let to = gateway().await;
    functions.serving(to, "http://mcle.example:4700");
    let mut inv = image("f", "img:1");
    for (k, v) in [
        (
            "AWS_ENDPOINT_URL",
            format!("http://localhost:{}", to.port()),
        ),
        ("PUBLIC", "http://mcle.example:4700/queue".into()),
        ("OTHER", "http://mcle.example:47000".into()),
    ] {
        inv.env.insert(k.into(), v);
    }
    inv.payload = Bytes::from_static(br#"{"fetch":"/hello"}"#);
    let out = ok(&functions.invoke(&inv).await);
    assert_eq!(
        (&out["status"], &out["body"]),
        (&json!(200), &json!("/hello"))
    );
    let inside = out["env"]["AWS_ENDPOINT_URL"].as_str().unwrap().to_string();
    assert!(inside.starts_with("http://127.0.0.1:"), "{inside}");
    assert_ne!(inside, format!("http://127.0.0.1:{}", to.port()));
    assert_eq!(out["env"]["PUBLIC"], format!("{inside}/queue"));
    assert_eq!(out["env"]["OTHER"], "http://mcle.example:47000");
    functions.shutdown().await;
}

#[tokio::test]
async fn a_container_that_never_polls_is_removed_and_other_peers_are_refused() {
    let fake = Fake::new();
    let functions = fake.functions(&[("MCLE_SIDECAR_TIMEOUT", "1")]);
    let out = functions.invoke(&image("f", "noric:1")).await;
    assert!(
        message(&out).contains("did not ask for an invocation"),
        "{out:?}"
    );
    fake.wait_calls("rm -f -v", 1).await;

    // The Runtime API takes connections from its container's address only.
    fake.set("ip", "127.0.0.9");
    let out = functions.invoke(&image("g", "img:1")).await;
    // It is cut off before it can take an invocation, and exits.
    assert_eq!(out.error.as_deref(), Some("Runtime.ExitError"), "{out:?}");
    assert!(!out.logs.contains("got "), "{}", out.logs);
    fake.wait_calls("rm -f -v", 2).await;
    functions.shutdown().await;
}

#[tokio::test]
async fn timeouts_resets_and_reaping_remove_only_their_own() {
    let fake = Fake::new();
    let functions = fake.functions(&[]);
    let mut slow = image("f", "img:1");
    slow.payload = Bytes::from_static(br#"{"sleep":30}"#);
    slow.timeout = Duration::from_millis(300);
    let out = functions.invoke(&slow).await;
    assert_eq!(out.error.as_deref(), Some("Sandbox.Timedout"), "{out:?}");
    fake.wait_calls("rm -f -v", 1).await;

    let mut a = image("a", "img:1");
    a.function = "sb-a|f".into();
    let mut b = image("b", "img:1");
    b.function = "sb-b|f".into();
    ok(&functions.invoke(&a).await);
    ok(&functions.invoke(&b).await);
    let sandbox = mcle_sdk::SandboxId("sb-a".into());
    functions.forget_history(&mcle_sdk::CloudId::AWS, "lambda", Some(&sandbox));
    let removed = fake.wait_calls("rm -f -v", 2).await;
    assert_eq!(removed.len(), 2, "{removed:?}");
    // The other sandbox's container is still warm.
    ok(&functions.invoke(&b).await);
    assert_eq!(fake.calls("run ").len(), 3);
    ok(&functions.invoke(&a).await);
    assert_eq!(fake.calls("run ").len(), 4);

    let own = std::process::id();
    fake.set("ps", &format!("dead1 999999999\nmine {own}\n"));
    fake.set(
        "networks",
        &format!("mcle-fn-999999999-0\nmcle-fn-{own}-9\nsomeone-elses\nmcle-fn-x\n"),
    );
    functions.reap_orphans().await.unwrap();
    assert!(fake
        .calls("rm -f -v")
        .contains(&"rm -f -v dead1".to_string()));
    assert_eq!(fake.calls("network rm"), ["network rm mcle-fn-999999999-0"]);
    for list in ["ps -a", "network ls"] {
        assert!(fake.calls(list)[0].contains("--filter label=mcle.sidecar=1"));
    }
    functions.shutdown().await;
    assert_eq!(fake.calls("network rm").len(), 2);
}

#[tokio::test]
async fn a_stop_waits_for_removals_that_are_under_way() {
    let fake = Fake::new();
    let functions = fake.functions(&[]);
    ok(&functions.invoke(&image("f", "img:1")).await);
    fake.set("slow-rm", "0.5");
    functions.forget_history(&mcle_sdk::CloudId::AWS, "lambda", None);
    functions.shutdown().await;
    assert_eq!(fake.records("removed").len(), 1);

    let fake = Fake::new();
    let functions = fake.functions(&[]);
    ok(&functions.invoke(&image("f", "img:1")).await);
    fake.set("slow-rm", "0.5");
    let host = functions.containers().unwrap().host().clone();
    let run = fake.dir.read_dir().unwrap().filter_map(|e| {
        let name = e.ok()?.file_name().into_string().ok()?;
        name.strip_suffix(".pid").map(String::from)
    });
    let ids: Vec<String> = run.collect();
    tokio::spawn(async move { host.remove(&ids).await });
    fake.wait_calls("rm -f -v", 1).await;
    functions.shutdown().await;
    assert_eq!(fake.records("removed").len(), 1);
}

#[tokio::test]
async fn fn_images_are_called_over_their_socket() {
    let fake = Fake::new();
    let functions = fake.functions(&[]);
    let mut inv = image("f", "iad.ocir.io/x/y:1");
    inv.image.as_mut().unwrap().protocol = ImageProtocol::Fn {
        content_type: "text/plain\r\nX-Injected: 1".into(),
    };
    inv.payload = Bytes::from_static(b"hello");
    let out = ok(&functions.invoke(&inv).await);
    assert_eq!(
        (&out["path"], &out["body"]),
        (&json!("/call"), &json!("hello"))
    );
    assert_eq!(out["headers"]["content-type"], "text/plainX-Injected: 1");
    assert!(out["headers"].get("x-injected").is_none());
    assert_eq!(out["headers"]["fn-call-id"], inv.request_id.as_str());
    assert_eq!(out["env"]["FN_FORMAT"], "http-stream");
    inv.payload = Bytes::from_static(b"fail");
    let out = functions.invoke(&inv).await;
    assert_eq!(out.error.as_deref(), Some("FunctionError"), "{out:?}");
    let run = &fake.calls("run ")[0];
    assert!(run.contains(":/tmp/iofs:rw"), "{run}");
    functions.shutdown().await;
}

#[tokio::test]
async fn an_fn_socket_that_links_out_of_its_directory_is_not_called() {
    let fake = Fake::new();
    let host = std::os::unix::net::UnixListener::bind(fake.dir.join("host.sock")).unwrap();
    host.set_nonblocking(true).unwrap();
    let functions = fake.functions(&[]);
    let mut inv = image("f", "escape:1");
    inv.image.as_mut().unwrap().protocol = ImageProtocol::Fn {
        content_type: "text/plain".into(),
    };
    let out = functions.invoke(&inv).await;
    assert!(
        message(&out).contains("link out of its directory"),
        "{out:?}"
    );
    assert!(host.accept().is_err(), "the host's socket was called");
    functions.shutdown().await;
}

#[tokio::test]
async fn zip_runtimes_run_in_aws_images_unless_the_user_says_otherwise() {
    let fake = Fake::new();
    let off = fake.functions(&[("MCLE_RUNTIME_IMAGES", "none")]);
    let out = off.invoke(&zipped("java21", "Hello::handle")).await;
    assert!(
        message(&out).contains("MCLE_RUNTIME_IMAGE_JAVA21"),
        "{out:?}"
    );
    assert!(fake.calls("").is_empty());

    let named = fake.functions(&[
        ("MCLE_RUNTIME_IMAGES", "none"),
        ("MCLE_RUNTIME_IMAGE_JAVA21", "my/java:21"),
    ]);
    let out = ok(&named.invoke(&zipped("java21", "Hello::handle")).await);
    assert_eq!(out["env"]["_HANDLER"], "Hello::handle");
    assert_eq!(out["env"]["LAMBDA_TASK_ROOT"], "/var/task");
    let run = &fake.calls("run ")[0];
    assert!(
        run.contains(":/var/task:ro") && run.ends_with("my/java:21 Hello::handle"),
        "{run}"
    );
    let out = named.invoke(&zipped("ruby3.3", "f.handler")).await;
    assert!(message(&out).contains("MCLE_RUNTIME_IMAGES"), "{out:?}");

    let aws = fake.functions(&[]);
    ok(&aws.invoke(&zipped("ruby3.3", "f.handler")).await);
    assert!(fake.calls("run ")[1].ends_with("public.ecr.aws/lambda/ruby:3.3 f.handler"));
    // With auto, what the host can run stays in process mode.
    let out = aws.invoke(&zipped("python3.12", "app.handler")).await;
    assert_eq!(
        out.error.as_deref(),
        Some("Runtime.ImportModuleError"),
        "{out:?}"
    );
    assert_eq!(fake.calls("run ").len(), 2);
    // Only Lambda's runtimes have images.
    let mut gcf = zipped("java21", "");
    gcf.flavor = Flavor::Gcf;
    assert!(message(&aws.invoke(&gcf).await).contains("process mode"));

    let forced = fake.functions(&[("MCLE_FUNCTIONS", "container")]);
    ok(&forced.invoke(&zipped("provided.al2023", "x")).await);
    let run = &fake.calls("run ")[2];
    assert!(
        run.contains("--entrypoint=/var/task/bootstrap")
            && run.ends_with("public.ecr.aws/lambda/provided:al2023"),
        "{run}"
    );
    for f in [off, named, aws, forced] {
        f.shutdown().await;
    }
}

#[test]
fn settings_are_checked() {
    for (k, v) in [
        ("MCLE_IMAGE_PULL", "sometimes"),
        ("MCLE_CONTAINER_EGRESS", "yes please"),
        ("MCLE_RUNTIME_IMAGES", "gcp"),
    ] {
        let settings = |n: &str| match n {
            "MCLE_SIDECARS" => Some("docker".to_string()),
            _ => (n == k).then(|| v.to_string()),
        };
        assert!(Functions::from_env(settings).is_err(), "{k}");
        // Without the flag they are not read.
        assert!(Functions::from_env(|n| (n == k).then(|| v.to_string())).is_ok());
    }
}
