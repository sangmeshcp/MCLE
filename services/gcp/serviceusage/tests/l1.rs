#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): services.enable, services.disable, services.get, services.list, services.batchEnable, services.batchGet

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_serviceusage::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn enable_and_disable() {
    let s = server().await;
    let svc = "/v1/projects/p/services/pubsub.googleapis.com";
    let r = s.json("GET", svc, &[], &Value::Null).await;
    assert_eq!(r.json()["state"], "DISABLED");
    let r = s
        .json("POST", &format!("{svc}:enable"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["done"], true);
    assert_eq!(r.json()["response"]["service"]["state"], "ENABLED");
    let r = s
        .json(
            "POST",
            "/v1/projects/p/services:batchEnable",
            &[],
            &json!({"serviceIds": ["run.googleapis.com", "kms.googleapis.com"]}),
        )
        .await;
    assert_eq!(
        r.json()["response"]["services"].as_array().unwrap().len(),
        2
    );
    let l = s
        .json(
            "GET",
            "/v1/projects/p/services?filter=state:ENABLED",
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(l["services"].as_array().unwrap().len(), 3);
    let r = s
        .json("GET", "/v1/projects/p/services:batchGet?names=projects/p/services/run.googleapis.com&names=projects/p/services/dns.googleapis.com", &[], &Value::Null)
        .await
        .json();
    assert_eq!(r["services"][0]["state"], "ENABLED");
    assert_eq!(r["services"][1]["state"], "DISABLED");
    s.json("POST", &format!("{svc}:disable"), &[], &json!({}))
        .await;
    let l = s
        .json(
            "GET",
            "/v1/projects/p/services?filter=state:ENABLED",
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(l["services"].as_array().unwrap().len(), 2);
}
