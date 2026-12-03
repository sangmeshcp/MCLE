#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.alertPolicies.create, projects.alertPolicies.get, projects.alertPolicies.list, projects.alertPolicies.patch, projects.alertPolicies.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_monitoring::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn alert_policies() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            "/v3/projects/p/alertPolicies",
            &[],
            &json!({"displayName": "cpu", "combiner": "OR", "conditions": [{"displayName": "c", "conditionThreshold": {"filter": "x", "comparison": "COMPARISON_GT"}}]}),
        )
        .await;
    let name = r.json()["name"].as_str().unwrap().to_string();
    assert!(name.starts_with("projects/p/alertPolicies/"));
    assert_eq!(r.json()["enabled"], true);
    let path = format!("/v3/{name}");
    let r = s
        .json(
            "PATCH",
            &format!("{path}?updateMask=displayName"),
            &[],
            &json!({"displayName": "mem"}),
        )
        .await;
    assert_eq!(r.json()["displayName"], "mem");
    assert_eq!(
        s.json("GET", &path, &[], &Value::Null).await.json()["combiner"],
        "OR"
    );
    assert_eq!(
        s.json("GET", "/v3/projects/p/alertPolicies", &[], &Value::Null)
            .await
            .json()["totalSize"],
        1
    );
    s.json("DELETE", &path, &[], &Value::Null).await;
    assert_eq!(s.json("GET", &path, &[], &Value::Null).await.status, 404);
}
