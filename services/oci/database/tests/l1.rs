// verifies(L1): CreateAutonomousDatabase, ListAutonomousDatabases, GetAutonomousDatabase, UpdateAutonomousDatabase, DeleteAutonomousDatabase, StartAutonomousDatabase, StopAutonomousDatabase, GenerateAutonomousDatabaseWallet
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20160918{path}"),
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
        (vec![mcle_svc_oci_database::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn autonomous_databases() {
    let s = server().await;
    assert_eq!(
        call(
            &s,
            "POST",
            "/autonomousDatabases",
            json!({"compartmentId": T, "dbName": "bad-name"})
        )
        .await
        .status,
        400
    );
    let a = ok(
        &s,
        "POST",
        "/autonomousDatabases",
        json!({"compartmentId": T, "dbName": "salesdb", "adminPassword": "x", "computeCount": 4}),
    )
    .await;
    let aid = id(&a);
    assert!(a.get("adminPassword").is_none());
    assert_eq!(a["lifecycleState"], "AVAILABLE");
    assert_eq!(a["dataStorageSizeInTBs"], 1);
    assert!(a["connectionStrings"]["high"]
        .as_str()
        .unwrap()
        .contains("salesdb_high"));
    assert_eq!(
        call(
            &s,
            "POST",
            "/autonomousDatabases",
            json!({"compartmentId": T, "dbName": "salesdb"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/autonomousDatabases?compartmentId={T}"),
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
            &format!("/autonomousDatabases/{aid}"),
            json!({"computeCount": 8})
        )
        .await["computeCount"],
        8
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/autonomousDatabases/{aid}"),
            Value::Null
        )
        .await["computeCount"],
        8
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/autonomousDatabases/{aid}/actions/stop"),
            Value::Null
        )
        .await["lifecycleState"],
        "STOPPED"
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/autonomousDatabases/{aid}/actions/start"),
            Value::Null
        )
        .await["lifecycleState"],
        "AVAILABLE"
    );
    let w = call(
        &s,
        "POST",
        &format!("/autonomousDatabases/{aid}/actions/generateWallet"),
        json!({"password": "p"}),
    )
    .await;
    assert_eq!(w.status, 200);
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/autonomousDatabases/{aid}"),
            Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/autonomousDatabases/{aid}"),
            Value::Null
        )
        .await["lifecycleState"],
        "TERMINATED"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/autonomousDatabases?compartmentId={T}"),
            Value::Null
        )
        .await,
        json!([])
    );
}
