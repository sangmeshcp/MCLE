#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.instances.create, projects.locations.instances.get, projects.locations.instances.list, projects.locations.instances.patch, projects.locations.instances.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_redis::facade(host, &*a)], vec![a])
    })
    .await
}

const INSTANCES: &str = "/v1/projects/p/locations/us-central1/instances";

#[tokio::test]
async fn instances() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            &format!("{INSTANCES}?instanceId=r1"),
            &[],
            &json!({"tier": "BASIC", "memorySizeGb": 1}),
        )
        .await;
    assert_eq!(r.json()["done"], true);
    assert_eq!(r.json()["response"]["state"], "READY");
    let i = format!("{INSTANCES}/r1");
    let r = s
        .json(
            "PATCH",
            &format!("{i}?updateMask=memorySizeGb"),
            &[],
            &json!({"memorySizeGb": 2}),
        )
        .await;
    assert_eq!(r.json()["response"]["memorySizeGb"], 2);
    assert_eq!(
        s.json("GET", &i, &[], &Value::Null).await.json()["port"],
        6379
    );
    assert_eq!(
        s.json("GET", INSTANCES, &[], &Value::Null).await.json()["instances"][0]["memorySizeGb"],
        2
    );
    assert_eq!(
        s.json("DELETE", &i, &[], &Value::Null).await.json()["done"],
        true
    );
    assert_eq!(s.json("GET", &i, &[], &Value::Null).await.status, 404);
}
