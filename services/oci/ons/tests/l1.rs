// verifies(L1): CreateTopic, ListTopics, GetTopic, UpdateTopic, DeleteTopic, CreateSubscription, ListSubscriptions, GetSubscription, UpdateSubscription, DeleteSubscription
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_ons::facade(host, &*a)], vec![a])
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
async fn topics_and_subscriptions() {
    let s = server().await;
    let t = ok(
        &s,
        "POST",
        "/topics",
        json!({"compartmentId": T, "name": "alerts"}),
    )
    .await;
    let tid = t["topicId"].as_str().unwrap().to_string();
    assert_eq!(t["id"], tid.as_str());
    assert!(t["apiEndpoint"]
        .as_str()
        .unwrap()
        .starts_with("https://notification."));
    assert_eq!(
        call(
            &s,
            "POST",
            "/topics",
            json!({"compartmentId": T, "name": "alerts"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/topics?compartmentId={T}"),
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
            &format!("/topics/{tid}"),
            json!({"description": "d"})
        )
        .await["description"],
        "d"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/topics/{tid}"), Value::Null).await["name"],
        "alerts"
    );

    assert_eq!(
        call(
            &s,
            "POST",
            "/subscriptions",
            json!({"compartmentId": T, "topicId": "nope", "protocol": "EMAIL", "endpoint": "a@b.c"})
        )
        .await
        .status,
        404
    );
    let sub = ok(
        &s,
        "POST",
        "/subscriptions",
        json!({"compartmentId": T, "topicId": tid, "protocol": "HTTPS", "endpoint": "https://x"}),
    )
    .await;
    let sid = id(&sub);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/subscriptions?compartmentId={T}&topicId={tid}"),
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
            &format!("/subscriptions/{sid}"),
            json!({"freeformTags": {"a": "b"}})
        )
        .await["freeformTags"]["a"],
        "b"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/subscriptions/{sid}"), Value::Null).await["protocol"],
        "HTTPS"
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/topics/{tid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", &format!("/subscriptions/{sid}"), Value::Null)
            .await
            .status,
        404
    );
    let s2 = ok(
        &s,
        "POST",
        "/topics",
        json!({"compartmentId": T, "name": "b"}),
    )
    .await;
    let sub2 = ok(&s, "POST", "/subscriptions", json!({"compartmentId": T, "topicId": s2["topicId"], "protocol": "EMAIL", "endpoint": "a@b.c"})).await;
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/subscriptions/{}", id(&sub2)),
            Value::Null
        )
        .await
        .status,
        204
    );
}
