// verifies(L1): InvokeFunction
// verifies(L1): GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs, CreateApplication, ListApplications, GetApplication, UpdateApplication, DeleteApplication, CreateFunction, ListFunctions, GetFunction, UpdateFunction, DeleteFunction
#![allow(clippy::unwrap_used, clippy::expect_used)]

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

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_functions::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn applications_and_functions() {
    let s = server().await;
    assert_eq!(
        call(
            &s,
            "POST",
            "/applications",
            json!({"compartmentId": T, "displayName": "a", "subnetIds": ["ocid1.subnet.oc1..nope"]})
        )
        .await
        .status,
        404
    );
    let r = call(
        &s,
        "POST",
        "/applications",
        json!({"compartmentId": T, "displayName": "a", "subnetIds": []}),
    )
    .await;
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let app = r.json();
    let aid = id(&app);
    assert_eq!(app["shape"], "GENERIC_X86");
    let w = ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await;
    assert_eq!(w["resources"][0]["entityType"], "application");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/workRequests/{wr}/errors"),
            Value::Null
        )
        .await,
        json!({"items": []})
    );
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}/logs"), Value::Null).await,
        json!({"items": []})
    );
    assert_eq!(
        call(
            &s,
            "POST",
            "/applications",
            json!({"compartmentId": T, "displayName": "a", "subnetIds": []})
        )
        .await
        .status,
        409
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
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/applications/{aid}"),
            json!({"config": {"A": "1"}})
        )
        .await["config"]["A"],
        "1"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/applications/{aid}"), Value::Null).await["config"]["A"],
        "1"
    );

    let f = ok(&s, "POST", "/functions", json!({"applicationId": aid, "displayName": "f", "image": "iad.ocir.io/x/y:1", "memoryInMBs": 256})).await;
    let fid = id(&f);
    assert_eq!(f["compartmentId"], T);
    assert!(f["invokeEndpoint"]
        .as_str()
        .unwrap()
        .contains(".functions.oci.oraclecloud.com"));
    assert_eq!(f["sourceDetails"]["image"], "iad.ocir.io/x/y:1");
    assert_eq!(f["imageDigest"], f["sourceDetails"]["imageDigest"]);
    assert_eq!(f["timeoutInSeconds"], 30);
    assert_eq!(
        call(
            &s,
            "POST",
            "/functions",
            json!({"applicationId": "nope", "displayName": "g", "image": "i"})
        )
        .await
        .status,
        404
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
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/functions/{fid}"),
            json!({"memoryInMBs": 512})
        )
        .await["memoryInMBs"],
        512
    );
    assert_eq!(
        ok(&s, "GET", &format!("/functions/{fid}"), Value::Null).await["memoryInMBs"],
        512
    );
    let host = f["invokeEndpoint"]
        .as_str()
        .unwrap()
        .trim_start_matches("https://")
        .to_string();
    let path = format!("/20181201/functions/{fid}/actions/invoke");
    let r = s
        .request(
            "POST",
            &path,
            &[("host", host.as_str()), ("content-type", "text/plain")],
            "not json",
        )
        .await;
    assert_eq!((r.status, r.text()), (200, "not json".to_string()));
    assert!(r.header("fn-call-id").is_some());
    let r = s
        .request(
            "POST",
            &path,
            &[("host", host.as_str()), ("fn-invoke-type", "detached")],
            "{}",
        )
        .await;
    assert_eq!(r.status, 202);
    assert_eq!(
        call(&s, "DELETE", &format!("/applications/{aid}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/functions/{fid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/functions/{fid}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/functions?applicationId={aid}"),
            Value::Null
        )
        .await,
        json!([])
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/functions/{fid}"), Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/applications/{aid}"), Value::Null)
            .await
            .status,
        204
    );
}
