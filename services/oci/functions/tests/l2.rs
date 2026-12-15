// verifies(L2): CreateApplication, ListApplications, GetApplication, UpdateApplication, DeleteApplication, CreateFunction, ListFunctions, GetFunction, UpdateFunction, DeleteFunction, InvokeFunction
#![allow(clippy::unwrap_used, clippy::expect_used)]

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20260325{path}"),
        &[("opc-client-info", "mcle-test")],
        &body,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_functions::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn invoke_executes_python_function_with_app_and_function_config() {
    let s = server().await;

    let app = ok(
        &s,
        "POST",
        "/applications",
        json!({
            "compartmentId": T,
            "displayName": "my-app",
            "subnetIds": [],
            "config": {"GREETING": "hello", "OVERRIDE_ME": "from-app"}
        }),
    )
    .await;
    let aid = app["id"].as_str().unwrap().to_string();
    assert_eq!(
        ok(&s, "GET", &format!("/applications/{aid}"), Value::Null).await["displayName"],
        "my-app"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/applications?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    ok(
        &s,
        "PUT",
        &format!("/applications/{aid}"),
        json!({"config": {"GREETING": "hi", "OVERRIDE_ME": "from-app"}}),
    )
    .await;

    let py = r#"
import os
def handler(event, ctx):
    if event.get("boom"):
        raise RuntimeError("kaboom")
    return {
        "msg": f"{os.environ['GREETING']} {event['who']}",
        "override": os.environ["OVERRIDE_ME"],
        "app": os.environ["FN_APP_NAME"],
        "fn": os.environ["FN_FN_NAME"],
    }
"#;
    let data_img = format!("data:text/x-python;base64,{}", B64.encode(py));

    let f = ok(
        &s,
        "POST",
        "/functions",
        json!({
            "applicationId": aid,
            "displayName": "greeter",
            "image": data_img,
            "memoryInMBs": 256,
            "config": {"OVERRIDE_ME": "from-fn"}
        }),
    )
    .await;
    let fid = f["id"].as_str().unwrap().to_string();
    let host = f["invokeEndpoint"]
        .as_str()
        .unwrap()
        .trim_start_matches("https://")
        .to_string();
    let invoke_path = format!("/20181201/functions/{fid}/actions/invoke");

    // Verify GetFunction & ListFunctions
    assert_eq!(
        ok(&s, "GET", &format!("/functions/{fid}"), Value::Null).await["displayName"],
        "greeter"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/functions?applicationId={aid}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );

    // Synchronous execution
    let r = s
        .request(
            "POST",
            &invoke_path,
            &[
                ("host", host.as_str()),
                ("content-type", "application/json"),
            ],
            r#"{"who":"oci"}"#,
        )
        .await;
    assert_eq!(r.status, 200, "body: {}", r.text());
    assert!(r.header("fn-call-id").is_some());
    let body = r.json();
    assert_eq!(body["msg"], "hi oci");
    assert_eq!(body["override"], "from-fn");
    assert_eq!(body["app"], "my-app");
    assert_eq!(body["fn"], "greeter");

    // The current API version serves the same invoke action.
    let current = s
        .request(
            "POST",
            &format!("/20260325/functions/{fid}/actions/invoke"),
            &[
                ("host", host.as_str()),
                ("content-type", "application/json"),
            ],
            r#"{"who":"oci"}"#,
        )
        .await;
    assert_eq!(current.status, 200, "body: {}", current.text());
    assert_eq!(current.json()["msg"], "hi oci");

    // Error propagation -> 502 FunctionInvokeFailed
    let err = s
        .request(
            "POST",
            &invoke_path,
            &[
                ("host", host.as_str()),
                ("content-type", "application/json"),
            ],
            r#"{"boom":true}"#,
        )
        .await;
    assert_eq!(err.status, 502);
    assert_eq!(err.json()["code"], "FunctionInvokeFailed");

    // UpdateFunction evicts cached runtime and applies updated config
    ok(
        &s,
        "PUT",
        &format!("/functions/{fid}"),
        json!({"config": {"OVERRIDE_ME": "updated-fn"}}),
    )
    .await;
    let r2 = s
        .request(
            "POST",
            &invoke_path,
            &[
                ("host", host.as_str()),
                ("content-type", "application/json"),
            ],
            r#"{"who":"world"}"#,
        )
        .await;
    assert_eq!(r2.status, 200);
    assert_eq!(r2.json()["override"], "updated-fn");

    // Detached invocation returns 202
    let det = s
        .request(
            "POST",
            &invoke_path,
            &[
                ("host", host.as_str()),
                ("content-type", "application/json"),
                ("fn-invoke-type", "detached"),
            ],
            r#"{"who":"async"}"#,
        )
        .await;
    assert_eq!(det.status, 202);
    assert!(det.header("fn-call-id").is_some());

    // Cleanup
    assert_eq!(
        call(&s, "DELETE", &format!("/functions/{fid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/applications/{aid}"), Value::Null)
            .await
            .status,
        204
    );
}

#[tokio::test]
async fn distinct_inline_functions_do_not_collide_in_code_cache() {
    let s = server().await;
    let app = ok(
        &s,
        "POST",
        "/applications",
        json!({"compartmentId": T, "displayName": "cache-app", "subnetIds": []}),
    )
    .await;
    let aid = app["id"].as_str().unwrap().to_string();

    let py_a = "def handler(event, ctx):\n    return {'which': 'A'}\n";
    let py_b = "def handler(event, ctx):\n    return {'which': 'B'}\n";
    let fa = ok(
        &s,
        "POST",
        "/functions",
        json!({
            "applicationId": aid,
            "displayName": "fn-a",
            "image": format!("data:text/x-python;base64,{}", B64.encode(py_a)),
        }),
    )
    .await;
    let fb = ok(
        &s,
        "POST",
        "/functions",
        json!({
            "applicationId": aid,
            "displayName": "fn-b",
            "image": format!("data:text/x-python;base64,{}", B64.encode(py_b)),
        }),
    )
    .await;

    let invoke = |f: &Value| {
        let fid = f["id"].as_str().unwrap();
        let host = f["invokeEndpoint"]
            .as_str()
            .unwrap()
            .trim_start_matches("https://")
            .to_string();
        let path = format!("/20181201/functions/{fid}/actions/invoke");
        (host, path)
    };
    let (ha, pa) = invoke(&fa);
    let (hb, pb) = invoke(&fb);
    let ra = s
        .request(
            "POST",
            &pa,
            &[("host", ha.as_str()), ("content-type", "application/json")],
            "{}",
        )
        .await;
    let rb = s
        .request(
            "POST",
            &pb,
            &[("host", hb.as_str()), ("content-type", "application/json")],
            "{}",
        )
        .await;
    assert_eq!(ra.status, 200);
    assert_eq!(rb.status, 200);
    assert_eq!(ra.json()["which"], "A");
    assert_eq!(rb.json()["which"], "B");
}
