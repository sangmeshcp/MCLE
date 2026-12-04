// verifies(L1): list_destinations, create_destination, get_destination, update_destination, delete_destination, test_destination
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const GUID: &str = "e0e0e0e0-0000-4000-8000-0000000000e1";
const H: &[(&str, &str)] = &[("host", "us-south.event-notifications.cloud.ibm.com")];

#[tokio::test]
async fn destinations() {
    let s = TestServer::start(|host| {
        let i = json!({"guid": GUID, "resource_id": "event-notifications", "state": "active", "region_id": "us-south"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &i)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_eventnotifications::facade(host, &*a)], vec![a])
    })
    .await;
    let base = format!("/event-notifications/v1/instances/{GUID}/destinations");
    let bad = json!({"name": "w", "type": "webhook", "config": {"params": {"url": "ftp://x", "verb": "post"}}});
    assert_eq!(s.json("POST", &base, H, &bad).await.status, 400);
    let body = json!({"name": "w", "type": "webhook", "config": {"params": {"url": "https://example.com/h", "verb": "post"}}});
    let d = s.json("POST", &base, H, &body).await;
    assert_eq!(d.status, 201);
    let id = d.json()["id"].as_str().unwrap().to_string();
    assert_eq!(s.json("POST", &base, H, &body).await.status, 409);
    let one = format!("{base}/{id}");
    assert_eq!(
        s.json("PATCH", &one, H, &json!({"description": "d"}))
            .await
            .json()["description"],
        "d"
    );
    assert_eq!(
        s.json("GET", &one, H, &Value::Null).await.json()["config"]["params"]["verb"],
        "post"
    );
    assert_eq!(
        s.json("GET", &base, H, &Value::Null).await.json()["total_count"],
        1
    );
    assert_eq!(
        s.json("POST", &format!("{one}/test"), H, &Value::Null)
            .await
            .json()["status"],
        "accepted"
    );
    assert_eq!(s.json("DELETE", &one, H, &Value::Null).await.status, 204);
    assert_eq!(s.json("GET", &one, H, &Value::Null).await.status, 404);
    assert_eq!(
        s.json(
            "GET",
            "/event-notifications/v1/instances/nope/destinations",
            H,
            &Value::Null
        )
        .await
        .status,
        404
    );
}
