#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.queues.create, projects.locations.queues.get, projects.locations.queues.list, projects.locations.queues.patch, projects.locations.queues.delete, projects.locations.queues.getIamPolicy, projects.locations.queues.setIamPolicy, projects.locations.queues.testIamPermissions, projects.locations.queues.pause, projects.locations.queues.resume, projects.locations.queues.purge

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_cloudtasks::facade(host, &*a)], vec![a])
    })
    .await
}

const QUEUES: &str = "/v2/projects/p/locations/us-central1/queues";

#[tokio::test]
async fn queues() {
    let s = server().await;
    let name = "projects/p/locations/us-central1/queues/q1";
    let r = s.json("POST", QUEUES, &[], &json!({"name": name})).await;
    assert_eq!(r.json()["state"], "RUNNING");
    assert_eq!(r.json()["rateLimits"]["maxBurstSize"], 100);
    let q = format!("{QUEUES}/q1");
    let r = s
        .json(
            "PATCH",
            &format!("{q}?updateMask=retryConfig"),
            &[],
            &json!({"retryConfig": {"maxAttempts": 5}}),
        )
        .await;
    assert_eq!(r.json()["retryConfig"]["maxAttempts"], 5);
    assert_eq!(
        s.json("POST", &format!("{q}:pause"), &[], &json!({}))
            .await
            .json()["state"],
        "PAUSED"
    );
    assert_eq!(
        s.json("POST", &format!("{q}:resume"), &[], &json!({}))
            .await
            .json()["state"],
        "RUNNING"
    );
    assert!(s
        .json("POST", &format!("{q}:purge"), &[], &json!({}))
        .await
        .json()["purgeTime"]
        .is_string());
    assert_eq!(
        s.json("GET", &q, &[], &Value::Null).await.json()["name"],
        name
    );
    assert_eq!(
        s.json("GET", QUEUES, &[], &Value::Null).await.json()["queues"][0]["name"],
        name
    );
    let policy = json!({"policy": {"bindings": [{"role": "roles/cloudtasks.enqueuer", "members": ["user:a@example.com"]}]}});
    assert_eq!(
        s.json("POST", &format!("{q}:setIamPolicy"), &[], &policy)
            .await
            .status,
        200
    );
    let r = s
        .json("POST", &format!("{q}:getIamPolicy"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["bindings"][0]["role"], "roles/cloudtasks.enqueuer");
    let r = s
        .json(
            "POST",
            &format!("{q}:testIamPermissions"),
            &[],
            &json!({"permissions": ["cloudtasks.queues.get"]}),
        )
        .await;
    assert_eq!(r.status, 200);
    s.json("DELETE", &q, &[], &Value::Null).await;
    assert_eq!(s.json("GET", &q, &[], &Value::Null).await.status, 404);
}
