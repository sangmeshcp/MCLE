#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.patch, projects.locations.jobs.delete, projects.locations.jobs.pause, projects.locations.jobs.resume, projects.locations.jobs.run

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (
            vec![mcle_svc_gcp_cloudscheduler::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

const JOBS: &str = "/v1/projects/p/locations/us-central1/jobs";

#[tokio::test]
async fn jobs() {
    let s = server().await;
    let name = "projects/p/locations/us-central1/jobs/j1";
    let r = s
        .json("POST", JOBS, &[], &json!({"name": name, "schedule": "*/5 * * * *", "httpTarget": {"uri": "https://example.com"}}))
        .await;
    assert_eq!(r.json()["name"], name);
    assert_eq!(r.json()["state"], "ENABLED");
    let j = format!("{JOBS}/j1");
    let r = s
        .json(
            "PATCH",
            &format!("{j}?updateMask=schedule"),
            &[],
            &json!({"schedule": "0 * * * *"}),
        )
        .await;
    assert_eq!(r.json()["schedule"], "0 * * * *");
    assert_eq!(
        s.json("POST", &format!("{j}:pause"), &[], &json!({}))
            .await
            .json()["state"],
        "PAUSED"
    );
    assert_eq!(
        s.json("POST", &format!("{j}:resume"), &[], &json!({}))
            .await
            .json()["state"],
        "ENABLED"
    );
    assert_eq!(
        s.json("POST", &format!("{j}:run"), &[], &json!({}))
            .await
            .json()["name"],
        name
    );
    assert_eq!(
        s.json("GET", &j, &[], &Value::Null).await.json()["schedule"],
        "0 * * * *"
    );
    assert_eq!(
        s.json("GET", JOBS, &[], &Value::Null).await.json()["jobs"][0]["name"],
        name
    );
    s.json("DELETE", &j, &[], &Value::Null).await;
    assert_eq!(
        s.json("POST", &format!("{j}:pause"), &[], &json!({}))
            .await
            .status,
        404
    );
}
