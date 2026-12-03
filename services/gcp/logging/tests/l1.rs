#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.sinks.create, projects.sinks.get, projects.sinks.list, projects.sinks.patch, projects.sinks.update, projects.sinks.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_logging::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn sinks() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            "/v2/projects/p/sinks?uniqueWriterIdentity=true",
            &[],
            &json!({"name": "s1", "destination": "storage.googleapis.com/b", "filter": "severity>=ERROR"}),
        )
        .await;
    assert_eq!(r.json()["name"], "s1");
    assert!(r.json()["writerIdentity"]
        .as_str()
        .unwrap()
        .starts_with("serviceAccount:"));
    let r = s
        .json(
            "PUT",
            "/v2/projects/p/sinks/s1?updateMask=filter",
            &[],
            &json!({"name": "s1", "filter": "severity>=WARNING"}),
        )
        .await;
    assert_eq!(r.json()["filter"], "severity>=WARNING");
    let r = s
        .json(
            "PATCH",
            "/v2/projects/p/sinks/s1?updateMask=description",
            &[],
            &json!({"description": "d"}),
        )
        .await;
    assert_eq!(r.json()["description"], "d");
    assert_eq!(
        s.json("GET", "/v2/projects/p/sinks/s1", &[], &Value::Null)
            .await
            .json()["destination"],
        "storage.googleapis.com/b"
    );
    assert_eq!(
        s.json("GET", "/v2/projects/p/sinks", &[], &Value::Null)
            .await
            .json()["sinks"][0]["name"],
        "s1"
    );
    s.json("DELETE", "/v2/projects/p/sinks/s1", &[], &Value::Null)
        .await;
    assert_eq!(
        s.json("GET", "/v2/projects/p/sinks/s1", &[], &Value::Null)
            .await
            .status,
        404
    );
}
