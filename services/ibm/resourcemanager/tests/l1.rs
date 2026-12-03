// verifies(L1): create_resource_group, list_resource_groups, get_resource_group, update_resource_group, delete_resource_group, list_quota_definitions, get_quota_definition
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "resource-controller.cloud.ibm.com")];

#[tokio::test]
async fn groups() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_resourcemanager::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let d = s
        .json("GET", "/v2/resource_groups?default=true", H, &Value::Null)
        .await
        .json();
    assert_eq!(d["resources"][0]["name"], "Default");
    let c = s
        .json("POST", "/v2/resource_groups", H, &json!({"name": "dev"}))
        .await;
    assert_eq!(c.status, 201);
    let id = c.json()["id"].as_str().unwrap().to_string();
    let dup = s
        .json("POST", "/v2/resource_groups", H, &json!({"name": "dev"}))
        .await;
    assert_eq!(dup.status, 409);
    let u = s
        .json(
            "PATCH",
            &format!("/v2/resource_groups/{id}"),
            H,
            &json!({"name": "prod"}),
        )
        .await
        .json();
    assert_eq!(u["name"], "prod");
    let g = s
        .json("GET", &format!("/v2/resource_groups/{id}"), H, &Value::Null)
        .await
        .json();
    assert_eq!(
        (g["state"].as_str(), g["default"].as_bool()),
        (Some("ACTIVE"), Some(false))
    );
    let q = s
        .json("GET", "/v2/quota_definitions", H, &Value::Null)
        .await
        .json();
    let qid = q["resources"][0]["id"].as_str().unwrap();
    assert_eq!(
        s.json(
            "GET",
            &format!("/v2/quota_definitions/{qid}"),
            H,
            &Value::Null
        )
        .await
        .status,
        200
    );
    let del = s
        .json(
            "DELETE",
            &format!("/v2/resource_groups/{id}"),
            H,
            &Value::Null,
        )
        .await;
    assert_eq!(del.status, 204);
    let nf = s
        .json("GET", &format!("/v2/resource_groups/{id}"), H, &Value::Null)
        .await;
    assert_eq!(nf.status, 404);
}
