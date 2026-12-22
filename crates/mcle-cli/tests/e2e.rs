#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_core::CoreOptions;
use mcle_gateway::GatewayConfig;
use mcle_sdk::IamMode;
use mcle_testkit::TestServer;
use serde_json::{json, Value};
use std::process::Command;
use std::time::Instant;

const SM_CREATE: (&str, &str) = ("x-amz-target", "secretsmanager.CreateSecret");
const JSON11: (&str, &str) = ("content-type", "application/x-amz-json-1.1");

async fn all(iam: IamMode) -> TestServer {
    TestServer::start_with(
        CoreOptions {
            seed: 3,
            ..Default::default()
        },
        GatewayConfig {
            iam,
            ..Default::default()
        },
        |host| {
            let p = mcle_bundle::plugins(host, &[]);
            (p.services, p.adapters)
        },
    )
    .await
}

async fn secret_count(s: &TestServer, sandbox: Option<&str>) -> usize {
    let mut h = vec![("x-amz-target", "secretsmanager.ListSecrets"), JSON11];
    if let Some(x) = sandbox {
        h.push(("x-mcle-sandbox", x));
    }
    s.request("POST", "/", &h, "{}").await.json()["SecretList"]
        .as_array()
        .unwrap()
        .len()
}

#[tokio::test]
async fn internal_endpoints_and_info() {
    let s = all(IamMode::Audit).await;
    assert_eq!(s.request("GET", "/_mcle/health", &[], "").await.status, 200);
    assert_eq!(s.request("GET", "/_mcle/ready", &[], "").await.status, 200);
    let info = s.info().await;
    assert_eq!(info["clouds"].as_array().unwrap().len(), 5);
    assert_eq!(info["iam"], "audit");
    let env = s
        .request("GET", "/_mcle/env?format=sh", &[], "")
        .await
        .text();
    assert!(env.contains("export AWS_ENDPOINT_URL=http://127.0.0.1:"));
    assert_eq!(s.request("GET", "/_mcle/nope", &[], "").await.status, 404);
}

#[tokio::test]
async fn cloud_detection() {
    let s = all(IamMode::Off).await;
    let r = s
        .json("GET", "/v2/resource_instances", &[], &Value::Null)
        .await;
    assert!(r.json().get("resources").is_some());
    assert_eq!(
        s.json("GET", "/n/", &[], &Value::Null).await.json(),
        json!("mcle")
    );
    let r = s
        .request("GET", "/whatever", &[("x-mcle-cloud", "gcp")], "")
        .await;
    assert_eq!(r.json()["error"]["status"], "UNIMPLEMENTED");
    let r = s
        .request("POST", "/", &[("x-amz-target", "Nope.Op"), JSON11], "{}")
        .await;
    assert_eq!(
        (r.status, r.json()["__type"].clone()),
        (501, json!("NotImplementedException"))
    );
}

#[tokio::test]
async fn coverage_report_and_strict_violations() {
    let s = all(IamMode::Audit).await;
    s.request("POST", "/", &[SM_CREATE, JSON11], r#"{"Name":"a"}"#)
        .await;
    s.request(
        "POST",
        "/",
        &[("x-amz-target", "secretsmanager.RotateSecret"), JSON11],
        r#"{"SecretId":"a"}"#,
    )
    .await;
    assert_eq!(s.report().await["calls"], 2);
    let strict = s
        .request("GET", "/_mcle/report?format=json&strict=L1", &[], "")
        .await
        .json();
    assert_eq!(
        strict["violations"],
        json!(["aws/secretsmanager/RotateSecret: fidelity L0"])
    );
    let junit = s
        .request("GET", "/_mcle/report?format=junit&strict=L2", &[], "")
        .await
        .text();
    assert!(junit.contains("failures=\"1\""));
}

const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");

fn sigv4(key: &str, service: &str) -> String {
    format!("AWS4-HMAC-SHA256 Credential={key}/20261222/us-east-1/{service}/aws4_request, SignedHeaders=host, Signature=x")
}

/// Every recorded call as `cloud/service/op level`.
async fn recorded(s: &TestServer) -> Vec<String> {
    let report = s.report().await;
    let s = |v: &Value| v.as_str().unwrap().to_string();
    report["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            format!(
                "{}/{}/{} {}",
                s(&e["cloud"]),
                s(&e["service"]),
                s(&e["op"]),
                s(&e["level"])
            )
        })
        .collect()
}

#[tokio::test]
async fn unmodelled_services_are_not_answered_by_a_neighbour() {
    let s = all(IamMode::Off).await;
    let auth = sigv4("test", "apigateway");
    let r = s
        .request("GET", "/restapis", &[("authorization", &auth)], "")
        .await;
    assert_eq!(
        (r.status, r.json()["__type"].clone()),
        (501, json!("NotImplementedException"))
    );
    let auth = sigv4("test", "elasticloadbalancing");
    let form = [("authorization", auth.as_str()), FORM];
    let classic = "Action=DescribeLoadBalancers&Version=2012-06-01";
    let r = s.request("POST", "/", &form, classic).await;
    assert_eq!(r.status, 501);
    assert!(r.text().contains("<Code>NotImplementedException</Code>"));
    let v2 = "Action=DescribeLoadBalancers&Version=2015-12-01";
    assert_eq!(s.request("POST", "/", &form, v2).await.status, 200);
    let r = s
        .request(
            "GET",
            "/v1/projects/p/locations/us-central1/clusters",
            &[("host", "managedkafka.googleapis.com")],
            "",
        )
        .await;
    assert_eq!(r.json()["error"]["status"], "UNIMPLEMENTED");
    let calls = recorded(&s).await;
    assert_eq!(calls[0], "aws/apigateway/<unknown> L0");
    assert_eq!(calls[1], "aws/elb/DescribeLoadBalancers L0");
    assert!(calls[2].starts_with("aws/elbv2/"));
    assert_eq!(calls[3], "gcp/managedkafka/<unknown> L0");
}

#[tokio::test]
async fn unrouted_errors_follow_the_callers_protocol() {
    let s = all(IamMode::Off).await;
    let auth = sigv4("test", "cloudformation");
    let body = "Action=ListStacks&Version=2010-05-15";
    let r = s
        .request("POST", "/", &[("authorization", &auth), FORM], body)
        .await;
    assert!(r.header("content-type").unwrap().starts_with("text/xml"));
    assert!(r.text().starts_with("<ErrorResponse>"));
    // Unsigned requests keep JSON.
    let r = s.request("POST", "/", &[FORM], "Action=Nope").await;
    assert_eq!(r.json()["__type"], "NotImplementedException");
}

#[tokio::test]
async fn grpc_is_unimplemented_in_the_callers_protocol() {
    let s = all(IamMode::Off).await;
    for (ct, header) in [
        ("application/grpc", "x-goog-api-client"),
        ("application/grpc+proto", "x-goog-api-client"),
    ] {
        let r = s
            .request(
                "POST",
                "/google.pubsub.v1.Publisher/CreateTopic",
                &[("content-type", ct), (header, "gl-python")],
                vec![0u8, 0, 0, 0, 1, 10],
            )
            .await;
        assert_eq!((r.status, r.header("grpc-status")), (200, Some("12")));
        assert!(r.header("grpc-message").unwrap().contains("REST transport"));
        assert!(r.body.is_empty());
    }
    assert_eq!(
        recorded(&s).await[0],
        "gcp/google.pubsub.v1.Publisher/CreateTopic L0"
    );
}

#[tokio::test]
async fn a_not_implemented_failure_counts_as_l0() {
    let s = all(IamMode::Off).await;
    let rg = "/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups/rg";
    let api = "?api-version=2021-04-01";
    s.json(
        "PUT",
        &format!("{rg}{api}"),
        &[],
        &json!({"location": "eastus"}),
    )
    .await;
    let deployment = format!("{rg}/providers/Microsoft.Resources/deployments/d{api}");
    let template = json!({"properties": {"mode": "Incremental", "template": {"resources": [{"type": "Microsoft.Storage/storageAccounts"}]}}});
    let r = s.json("PUT", &deployment, &[], &template).await;
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (501, json!("NotImplemented"))
    );
    assert_eq!(
        s.json("GET", &deployment, &[], &Value::Null).await.status,
        404
    );
    let linked = json!({"properties": {"templateLink": {"uri": "https://example.com/t.json"}}});
    assert_eq!(s.json("PUT", &deployment, &[], &linked).await.status, 501);
    let symbolic = json!({"properties": {"template": {"resources": {"a": {}}}}});
    assert_eq!(s.json("PUT", &deployment, &[], &symbolic).await.status, 501);
    let empty = json!({"properties": {"mode": "Incremental", "template": {"resources": []}}});
    let r = s.json("PUT", &deployment, &[], &empty).await;
    assert_eq!(r.json()["properties"]["provisioningState"], "Succeeded");
    let calls = recorded(&s).await;
    assert_eq!(calls[1], "azure/arm/Resources_CreateOrUpdate L0");
    assert!(!calls[5].ends_with(" L0"), "{}", calls[5]);

    // An injected error of the same kind is a test's own doing, not a gap.
    let rule = json!({"cloud": "aws", "op": "CreateSecret", "error": {"code": "NotImplementedException", "status": 501}, "times": 1});
    s.json("POST", "/_mcle/faults", &[], &rule).await;
    let r = s
        .request("POST", "/", &[SM_CREATE, JSON11], r#"{"Name":"a"}"#)
        .await;
    assert_eq!(r.status, 501);
    let last = recorded(&s).await.pop().unwrap();
    assert!(
        last.starts_with("aws/secretsmanager/CreateSecret") && !last.ends_with(" L0"),
        "{last}"
    );
}

#[tokio::test]
async fn twelve_digit_access_keys_select_the_account() {
    let s = all(IamMode::Enforce).await;
    let call = |key: &'static str, action: &'static str| {
        let s = &s;
        async move {
            let auth = sigv4(key, "sqs");
            let target = format!("AmazonSQS.{action}");
            s.request(
                "POST",
                "/",
                &[
                    ("authorization", auth.as_str()),
                    ("x-amz-target", &target),
                    ("content-type", "application/x-amz-json-1.0"),
                ],
                r#"{"QueueName":"q"}"#,
            )
            .await
        }
    };
    assert_eq!(call("111111111111", "CreateQueue").await.status, 200);
    assert_eq!(call("111111111111", "GetQueueUrl").await.status, 200);
    assert_eq!(call("222222222222", "GetQueueUrl").await.status, 404);
    assert_eq!(call("test", "GetQueueUrl").await.status, 404);
}

#[test]
fn run_strict_fails_on_a_not_implemented_option() {
    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let script = r#"rg="$MCLE_ENDPOINT/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups/rg"
curl -s -o /dev/null -X PUT "$rg?api-version=2021-04-01" -H 'content-type: application/json' -d '{"location":"eastus"}'
curl -s -o /dev/null -X PUT "$rg/providers/Microsoft.Resources/deployments/d?api-version=2021-04-01" -H 'content-type: application/json' -d '{"properties":{"template":{"resources":[{}]}}}'"#;
    let out = mcle()
        .args(["run", "--strict=L1", "--", "sh", "-c", script])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(10));
    assert!(String::from_utf8_lossy(&out.stderr)
        .contains("azure/arm/Resources_CreateOrUpdate: fidelity L0"));
}

#[tokio::test]
async fn fault_injection() {
    let s = all(IamMode::Off).await;
    let rule = json!({"cloud": "aws", "op": "CreateSecret", "error": {"code": "ThrottlingException", "status": 400}, "times": 1});
    assert_eq!(
        s.json("POST", "/_mcle/faults", &[], &rule).await.status,
        200
    );
    let r = s
        .request("POST", "/", &[SM_CREATE, JSON11], r#"{"Name":"a"}"#)
        .await;
    assert_eq!(
        (r.status, r.json()["__type"].clone()),
        (400, json!("ThrottlingException"))
    );
    assert_eq!(
        s.request("POST", "/", &[SM_CREATE, JSON11], r#"{"Name":"a"}"#)
            .await
            .status,
        200
    );
    assert_eq!(
        s.report().await["entries"][0]["fault"],
        "aws/*/CreateSecret"
    );
}

#[tokio::test]
async fn iam_explain_records_decisions() {
    let s = all(IamMode::Audit).await;
    let r = s
        .request("POST", "/", &[SM_CREATE, JSON11], r#"{"Name":"a"}"#)
        .await;
    let rid = r.header("x-amzn-requestid").unwrap().to_string();
    let ex = s
        .request(
            "GET",
            &format!("/_mcle/iam/explain?request_id={rid}"),
            &[],
            "",
        )
        .await
        .json();
    assert_eq!(ex["request"]["action"], "secretsmanager:CreateSecret");
    assert_eq!(ex["request"]["resource"], "a");
    assert_eq!(ex["outcome"]["label"], "allow");
}

#[tokio::test]
async fn sandboxes_and_state_round_trip() {
    let s = all(IamMode::Off).await;
    let sb = s
        .json("POST", "/_mcle/sandboxes", &[], &json!({"id": "t1"}))
        .await
        .json();
    assert_eq!(sb["env"]["AWS_ACCESS_KEY_ID"], sb["access_key"]);
    s.request(
        "POST",
        "/",
        &[SM_CREATE, JSON11, ("x-mcle-sandbox", "t1")],
        r#"{"Name":"in-sb"}"#,
    )
    .await;
    assert_eq!(secret_count(&s, Some("t1")).await, 1);
    assert_eq!(secret_count(&s, None).await, 0);

    let snap = s
        .request("GET", "/_mcle/state/export", &[], "")
        .await
        .json();
    assert_eq!(snap["format"], "mcle-state/v1");
    s.request("POST", "/_mcle/reset", &[], "").await;
    assert_eq!(secret_count(&s, Some("t1")).await, 0);
    assert_eq!(
        s.json("POST", "/_mcle/state/import", &[], &snap)
            .await
            .status,
        200
    );
    assert_eq!(secret_count(&s, Some("t1")).await, 1);
    assert_eq!(
        s.request("DELETE", "/_mcle/sandboxes/t1", &[], "")
            .await
            .status,
        200
    );
    assert_eq!(secret_count(&s, Some("t1")).await, 0);
}

fn mcle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mcle"))
}

#[test]
fn run_wrapper_exit_codes_and_env() {
    let ok = mcle()
        .args([
            "run",
            "--",
            "sh",
            "-c",
            "test -n \"$AWS_ENDPOINT_URL\" && test -n \"$MCLE_ENDPOINT\"",
        ])
        .status()
        .unwrap();
    assert_eq!(ok.code(), Some(0));
    assert_eq!(
        mcle()
            .args(["run", "--", "sh", "-c", "exit 7"])
            .status()
            .unwrap()
            .code(),
        Some(7)
    );
    assert_eq!(
        mcle()
            .args(["run", "--iam=bogus", "--", "true"])
            .status()
            .unwrap()
            .code(),
        Some(2)
    );
}

#[test]
fn run_strict_fails_on_l0_call() {
    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let script = r#"curl -s -o /dev/null -X POST "$MCLE_ENDPOINT/" -H 'x-amz-target: secretsmanager.RotateSecret' -H 'content-type: application/x-amz-json-1.1' -d '{"SecretId":"x"}'"#;
    let dir = std::env::temp_dir().join(format!("mcle-artifacts-{}", std::process::id()));
    let st = mcle()
        .args(["run", "--strict=L1", "--artifacts-dir"])
        .arg(&dir)
        .args(["--", "sh", "-c", script])
        .status()
        .unwrap();
    assert_eq!(st.code(), Some(10));
    assert!(std::fs::read_to_string(dir.join("report.md"))
        .unwrap()
        .contains("RotateSecret"));
    assert!(dir.join("state.json").exists() && dir.join("report.xml").exists());
    std::fs::remove_dir_all(dir).ok();
}

#[test]
fn run_true_is_fast() {
    let t = Instant::now();
    assert!(mcle()
        .args(["run", "--", "true"])
        .status()
        .unwrap()
        .success());
    let limit = if cfg!(debug_assertions) { 2000 } else { 300 };
    assert!(
        t.elapsed().as_millis() < limit,
        "mcle run -- true took {:?}",
        t.elapsed()
    );
}

#[test]
fn env_prints_exports() {
    let out = mcle()
        .args(["env", "--cloud", "aws", "--url", "http://h:1"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("export AWS_ENDPOINT_URL=http://h:1"));
    assert!(!s.contains("AZURE_"));
}

#[tokio::test]
async fn bundle_conformance() {
    let s = all(IamMode::Off).await;
    mcle_testkit::conformance::adapter_errors(&s).await;
    let host = mcle_core::build_host(&CoreOptions::default()).unwrap();
    mcle_testkit::conformance::metadata(&mcle_bundle::plugins(&host, &[]).services);
}

// Snapshots written by older releases must keep loading (docs/decisions/0006).
#[tokio::test]
async fn golden_v1_snapshot_still_loads() {
    let fixture = include_str!("../../mcle-persist/tests/fixtures/state-v1.json");
    let snap: Value = serde_json::from_str(fixture).unwrap();
    let s = all(IamMode::Off).await;
    assert_eq!(
        s.json("POST", "/_mcle/state/import", &[], &snap)
            .await
            .status,
        200
    );

    let d = s
        .request(
            "POST",
            "/",
            &[("x-amz-target", "secretsmanager.DescribeSecret"), JSON11],
            r#"{"SecretId":"golden"}"#,
        )
        .await;
    assert_eq!(
        (d.status, d.json()["Description"].clone()),
        (200, json!("v1"))
    );

    let sub = "/subscriptions/00000000-0000-0000-0000-000000000000/resourcegroups/golden";
    let kv = s
        .json(
            "GET",
            &format!("{sub}/providers/Microsoft.KeyVault/vaults/kv?api-version=2023-07-01"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(kv.json()["properties"]["sku"]["name"], "standard");

    let g = s
        .json("GET", "/v1/projects/golden/secrets/s1", &[], &Value::Null)
        .await;
    assert_eq!(g.json()["labels"]["v"], "1");

    assert_eq!(
        s.json("GET", "/n/mcle/b/golden/", &[], &Value::Null)
            .await
            .status,
        200
    );

    let ibm = s
        .json("GET", "/v2/resource_instances", &[], &Value::Null)
        .await
        .json();
    assert_eq!(ibm["resources"][0]["name"], "golden");
}

#[test]
fn tf_wrapper_proxies_cloud_hosts_and_keeps_state() {
    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("mcle-tf-{}", std::process::id()));
    let state = dir.join("state.json");
    let tf = |script: &str| {
        mcle()
            .args(["tf", "--ca-dir"])
            .arg(dir.join("ca"))
            .arg("--state")
            .arg(&state)
            .args(["--terraform", "sh", "--", "-c", script])
            .status()
            .unwrap()
            .code()
    };
    // Real hostnames reach the emulator through the proxy, without DNS or egress.
    let sm = |target: &str, body: &str| {
        format!(
            "curl -sf https://secretsmanager.us-east-1.amazonaws.com/ -H 'x-amz-target: secretsmanager.{target}' -H 'content-type: application/x-amz-json-1.1' -H 'authorization: AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/secretsmanager/aws4_request, SignedHeaders=host, Signature=x' -d '{body}'"
        )
    };
    let create = format!(
        r#"test -n "$ARM_SUBSCRIPTION_ID" && test -n "$GOOGLE_OAUTH_ACCESS_TOKEN" && test -f "$OCI_CONFIG_FILE" && test -z "$AWS_ENDPOINT_URL" && {} >/dev/null"#,
        sm("CreateSecret", r#"{"Name":"kept","SecretString":"v"}"#)
    );
    assert_eq!(tf(&create), Some(0));
    assert!(state.exists());
    let list = format!("{} | grep -q kept", sm("ListSecrets", "{}"));
    assert_eq!(tf(&list), Some(0));
    std::fs::remove_dir_all(dir).ok();
}

#[cfg(unix)]
#[test]
fn tf_check_pipeline_artifacts_drift_and_leak_detection() {
    use std::os::unix::fs::PermissionsExt;

    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("mcle-tf-check-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let fake_tf = dir.join("fake-tf.sh");
    let script = r#"#!/bin/sh
set -eu
cmd="$1"
shift
sm() {
  curl -sf https://secretsmanager.us-east-1.amazonaws.com/ \
    -H "x-amz-target: secretsmanager.$1" \
    -H 'content-type: application/x-amz-json-1.1' \
    -H 'authorization: AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/secretsmanager/aws4_request, SignedHeaders=host, Signature=x' \
    -d "$2" >/dev/null
}
case "$cmd" in
  init|validate)
    exit 0
    ;;
  plan)
    for a in "$@"; do
      if [ "$a" = "-detailed-exitcode" ]; then
        if [ "${FAKE_TF_DRIFT:-0}" = "1" ]; then
          exit 2
        fi
        exit 0
      fi
    done
    exit 0
    ;;
  show)
    printf '{"resource_changes":[{"type":"aws_secretsmanager_secret","change":{"actions":["create"]}}]}'
    exit 0
    ;;
  apply)
    sm CreateSecret '{"Name":"tf-check-secret","SecretString":"v"}'
    exit 0
    ;;
  destroy)
    if [ "${FAKE_TF_LEAK:-0}" != "1" ]; then
      sm DeleteSecret '{"SecretId":"tf-check-secret","ForceDeleteWithoutRecovery":true}'
    fi
    exit 0
    ;;
esac
exit 1
"#;
    std::fs::write(&fake_tf, script).unwrap();
    std::fs::set_permissions(&fake_tf, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Happy path: all stages pass, artifacts + exported state written, assert-empty passes.
    let artifacts = dir.join("artifacts");
    let exported = dir.join("exported.json");
    let status = mcle()
        .args(["tf", "--ca-dir"])
        .arg(dir.join("ca"))
        .args(["check", "--dir"])
        .arg(&dir)
        .arg("--terraform")
        .arg(&fake_tf)
        .arg("--artifacts-dir")
        .arg(&artifacts)
        .args(["--artifacts", "always", "--export-state"])
        .arg(&exported)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
    assert!(artifacts.join("plan.json").exists());
    assert!(artifacts.join("iam-audit.json").exists());
    assert!(artifacts.join("tf-check.xml").exists());
    assert!(artifacts.join("report.xml").exists());
    let report: Value =
        serde_json::from_slice(&std::fs::read(artifacts.join("tf-check.json")).unwrap()).unwrap();
    assert_eq!(report["passed"], true);
    assert_eq!(report["resource_types"]["aws_secretsmanager_secret"], 1);
    assert!(std::fs::read_to_string(&exported)
        .unwrap()
        .contains("tf-check-secret"));

    // 2. Drift detection: idempotency plan returning exit code 2 fails the check with exit code 2.
    let drift_status = mcle()
        .env("FAKE_TF_DRIFT", "1")
        .args(["tf", "--ca-dir"])
        .arg(dir.join("ca"))
        .args(["check", "--dir"])
        .arg(&dir)
        .arg("--terraform")
        .arg(&fake_tf)
        .status()
        .unwrap();
    assert_eq!(drift_status.code(), Some(2));

    // 3. Leak detection: destroy leaving resources behind fails assert-empty.
    let leak_artifacts = dir.join("leak-artifacts");
    let leak_status = mcle()
        .env("FAKE_TF_LEAK", "1")
        .args(["tf", "--ca-dir"])
        .arg(dir.join("ca"))
        .args(["check", "--dir"])
        .arg(&dir)
        .arg("--terraform")
        .arg(&fake_tf)
        .arg("--artifacts-dir")
        .arg(&leak_artifacts)
        .status()
        .unwrap();
    assert_eq!(leak_status.code(), Some(1));
    let leak_report: Value =
        serde_json::from_slice(&std::fs::read(leak_artifacts.join("tf-check.json")).unwrap())
            .unwrap();
    assert_eq!(leak_report["passed"], false);
    assert!(!leak_report["leaked_keys"].as_array().unwrap().is_empty());

    std::fs::remove_dir_all(dir).ok();
}

#[cfg(unix)]
#[test]
fn seed_file_and_init_dir_populate_emulator_at_startup() {
    if Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("mcle-seed-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let init_dir = dir.join("init");
    std::fs::create_dir_all(&init_dir).unwrap();

    let seed_yaml = r#"
aws:
  buckets:
    - name: seeded-bucket
      objects:
        - key: hello.txt
          body: "hello-from-seed"
  secrets:
    - name: seeded/secret
      value: "top-secret"
  parameters:
    - name: /app/mode
      value: "seeded"
  queues:
    - seeded-queue
"#;
    std::fs::write(init_dir.join("01-mcle.seed.yaml"), seed_yaml).unwrap();
    std::fs::write(
        init_dir.join("02-extra.sh"),
        r#"#!/bin/sh
set -eu
curl -sf -X POST "$MCLE_ENDPOINT/" \
  -H 'x-amz-target: secretsmanager.CreateSecret' \
  -H 'content-type: application/x-amz-json-1.1' \
  -d '{"Name":"from-init-script","SecretString":"ok"}' >/dev/null
"#,
    )
    .unwrap();

    let verify = r#"
set -eu
curl -sf "$MCLE_ENDPOINT/seeded-bucket/hello.txt" | grep -q "hello-from-seed"
curl -sf -X POST "$MCLE_ENDPOINT/" \
  -H 'x-amz-target: secretsmanager.ListSecrets' \
  -H 'content-type: application/x-amz-json-1.1' \
  -d '{}' | grep -q "seeded/secret"
curl -sf -X POST "$MCLE_ENDPOINT/" \
  -H 'x-amz-target: secretsmanager.ListSecrets' \
  -H 'content-type: application/x-amz-json-1.1' \
  -d '{}' | grep -q "from-init-script"
curl -sf -X POST "$MCLE_ENDPOINT/" \
  -H 'x-amz-target: AmazonSSM.GetParameter' \
  -H 'content-type: application/x-amz-json-1.1' \
  -d '{"Name":"/app/mode"}' | grep -q "seeded"
"#;
    let status = mcle()
        .args(["run", "--init-dir"])
        .arg(&init_dir)
        .args(["--", "sh", "-c", verify])
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));

    std::fs::remove_dir_all(dir).ok();
}
