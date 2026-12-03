// verifies(L1): list_catalog_entries, get_catalog_entry, get_child_objects
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::Value;

const H: &[(&str, &str)] = &[("host", "globalcatalog.cloud.ibm.com")];

#[tokio::test]
async fn catalog() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_globalcatalog::facade(host, &*a)], vec![a])
    })
    .await;
    let get = |p: String| {
        let s = &s;
        async move { s.json("GET", &p, H, &Value::Null).await }
    };
    let found = get("/api/v1/?q=kms&include=*".into()).await.json();
    assert_eq!(
        found["resources"][0]["metadata"]["service"]["rc_provisionable"],
        true
    );
    let id = found["resources"][0]["id"].as_str().unwrap().to_string();
    let plans = get(format!("/api/v1/{id}/plan")).await.json();
    let plan = plans["resources"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        get(format!("/api/v1/{plan}")).await.json()["name"],
        "tiered-pricing"
    );
    let deps = get(format!("/api/v1/{plan}/deployment?include=*"))
        .await
        .json();
    assert_eq!(
        deps["resources"][0]["metadata"]["deployment"]["location"],
        "us-south"
    );
    assert_eq!(get("/api/v1/nope".into()).await.status, 404);
}
