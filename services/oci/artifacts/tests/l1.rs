// verifies(L1): CreateContainerRepository, ListContainerRepositories, GetContainerRepository, UpdateContainerRepository, DeleteContainerRepository
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_artifacts::facade(host, &*a)], vec![a])
    })
    .await
}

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

#[tokio::test]
async fn container_repositories() {
    let s = server().await;
    let r = ok(
        &s,
        "POST",
        "/container/repositories",
        json!({"compartmentId": T, "displayName": "team/app"}),
    )
    .await;
    let rid = id(&r);
    assert_eq!(r["lifecycleState"], "AVAILABLE");
    assert_eq!(r["isPublic"], false);
    assert_eq!(
        call(
            &s,
            "POST",
            "/container/repositories",
            json!({"compartmentId": T, "displayName": "team/app"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/container/repositories?compartmentId={T}"),
            Value::Null
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/container/repositories/{rid}"),
            json!({"isImmutable": true})
        )
        .await["isImmutable"],
        true
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/container/repositories/{rid}"),
            Value::Null
        )
        .await["displayName"],
        "team/app"
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/container/repositories/{rid}"),
            Value::Null
        )
        .await
        .status,
        204
    );
}
