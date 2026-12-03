#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.connectors.create, projects.locations.connectors.get, projects.locations.connectors.list, projects.locations.connectors.patch, projects.locations.connectors.delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_vpcaccess::facade(host, &*a)], vec![a])
    })
    .await
}

const CONNECTORS: &str = "/v1/projects/p/locations/us-central1/connectors";

#[tokio::test]
async fn connectors() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            &format!("{CONNECTORS}?connectorId=c1"),
            &[],
            &json!({"ipCidrRange": "10.8.0.0/28", "network": "default"}),
        )
        .await;
    assert_eq!(r.json()["response"]["state"], "READY");
    let c = format!("{CONNECTORS}/c1");
    let r = s
        .json(
            "PATCH",
            &format!("{c}?updateMask=maxInstances"),
            &[],
            &json!({"maxInstances": 5}),
        )
        .await;
    assert_eq!(r.json()["response"]["maxInstances"], 5);
    assert_eq!(
        s.json("GET", &c, &[], &Value::Null).await.json()["ipCidrRange"],
        "10.8.0.0/28"
    );
    assert_eq!(
        s.json("GET", CONNECTORS, &[], &Value::Null).await.json()["connectors"][0]["minInstances"],
        2
    );
    assert_eq!(
        s.json("DELETE", &c, &[], &Value::Null).await.json()["done"],
        true
    );
    assert_eq!(s.json("GET", &c, &[], &Value::Null).await.status, 404);
}
