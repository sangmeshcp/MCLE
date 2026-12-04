// verifies(L1): CreateRule, ListRules, GetRule, UpdateRule, DeleteRule
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_events::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20181201{path}"),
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

#[tokio::test]
async fn rules() {
    let s = server().await;
    let r = ok(&s, "POST", "/rules", json!({"compartmentId": T, "displayName": "r", "isEnabled": true, "condition": "{}", "actions": {"actions": []}})).await;
    let rid = id(&r);
    assert_eq!(r["lifecycleState"], "ACTIVE");
    assert_eq!(
        ok(&s, "GET", &format!("/rules?compartmentId={T}"), Value::Null)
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
            &format!("/rules/{rid}"),
            json!({"isEnabled": false})
        )
        .await["isEnabled"],
        false
    );
    assert_eq!(
        ok(&s, "GET", &format!("/rules/{rid}"), Value::Null).await["isEnabled"],
        false
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/rules/{rid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", &format!("/rules/{rid}"), Value::Null)
            .await
            .status,
        404
    );
}
