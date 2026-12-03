#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.topics.create, projects.topics.get, projects.topics.list, projects.topics.patch, projects.topics.delete, projects.topics.getIamPolicy, projects.topics.setIamPolicy, projects.topics.testIamPermissions, projects.subscriptions.create, projects.subscriptions.get, projects.subscriptions.list, projects.subscriptions.patch, projects.subscriptions.delete, projects.subscriptions.getIamPolicy, projects.subscriptions.setIamPolicy, projects.subscriptions.testIamPermissions

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_pubsub::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn topics_and_subscriptions() {
    let s = server().await;
    let r = s
        .json(
            "PUT",
            "/v1/projects/p/topics/t1",
            &[],
            &json!({"labels": {"a": "b"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(r.json()["name"], "projects/p/topics/t1");
    assert_eq!(
        s.json("PUT", "/v1/projects/p/topics/t1", &[], &json!({}))
            .await
            .status,
        409
    );
    let r = s
        .json(
            "PATCH",
            "/v1/projects/p/topics/t1",
            &[],
            &json!({"topic": {"labels": {"x": "y"}}, "updateMask": "labels"}),
        )
        .await;
    assert_eq!(r.json()["labels"], json!({"x": "y"}));
    let l = s
        .json("GET", "/v1/projects/p/topics", &[], &Value::Null)
        .await;
    assert_eq!(l.json()["topics"][0]["name"], "projects/p/topics/t1");

    let r = s
        .json(
            "PUT",
            "/v1/projects/p/subscriptions/s1",
            &[],
            &json!({"topic": "projects/p/topics/t1", "ackDeadlineSeconds": 20}),
        )
        .await;
    assert_eq!(r.json()["ackDeadlineSeconds"], 20);
    assert_eq!(r.json()["messageRetentionDuration"], "604800s");
    let sub = s
        .json("GET", "/v1/projects/p/subscriptions/s1", &[], &Value::Null)
        .await
        .json();
    assert_eq!(sub["topic"], "projects/p/topics/t1");
    s.json(
        "PATCH",
        "/v1/projects/p/subscriptions/s1",
        &[],
        &json!({"subscription": {"ackDeadlineSeconds": 30}, "updateMask": "ackDeadlineSeconds"}),
    )
    .await;
    let l = s
        .json("GET", "/v1/projects/p/subscriptions", &[], &Value::Null)
        .await
        .json();
    assert_eq!(l["subscriptions"][0]["ackDeadlineSeconds"], 30);

    for (path, role) in [
        ("topics/t1", "roles/pubsub.publisher"),
        ("subscriptions/s1", "roles/pubsub.subscriber"),
    ] {
        let base = format!("/v1/projects/p/{path}");
        let policy =
            json!({"policy": {"bindings": [{"role": role, "members": ["user:a@example.com"]}]}});
        let r = s
            .json("POST", &format!("{base}:setIamPolicy"), &[], &policy)
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        let r = s
            .json("GET", &format!("{base}:getIamPolicy"), &[], &Value::Null)
            .await;
        assert_eq!(r.json()["bindings"][0]["role"], role);
        let r = s
            .json(
                "POST",
                &format!("{base}:testIamPermissions"),
                &[],
                &json!({"permissions": ["pubsub.topics.get"]}),
            )
            .await;
        assert_eq!(r.status, 200);
    }
    let r = s
        .json(
            "GET",
            "/v1/projects/p/topics/nope:getIamPolicy",
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(r.status, 404);

    assert_eq!(
        s.json(
            "DELETE",
            "/v1/projects/p/subscriptions/s1",
            &[],
            &Value::Null
        )
        .await
        .status,
        200
    );
    s.json("DELETE", "/v1/projects/p/topics/t1", &[], &Value::Null)
        .await;
    let r = s
        .json("GET", "/v1/projects/p/topics/t1", &[], &Value::Null)
        .await;
    assert_eq!(r.status, 404);
}
