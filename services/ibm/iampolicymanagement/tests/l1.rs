// verifies(L1): create_v2_policy, get_v2_policy, list_v2_policies, replace_v2_policy, delete_v2_policy, list_roles
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "iam.cloud.ibm.com")];

#[tokio::test]
async fn v2_policies() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_iampolicymanagement::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let roles = s
        .json("GET", "/v2/roles?service_name=kms", H, &Value::Null)
        .await
        .json();
    let reader = roles["service_roles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["display_name"] == "Reader")
        .unwrap()["crn"]
        .clone();
    let body = json!({
        "type": "authorization",
        "subject": {"attributes": [{"key": "serviceName", "operator": "stringEquals", "value": "cloud-object-storage"}]},
        "control": {"grant": {"roles": [{"role_id": reader}]}},
        "resource": {"attributes": [{"key": "serviceName", "operator": "stringEquals", "value": "kms"},
            {"key": "accountId", "operator": "stringEquals", "value": "acc"}]},
    });
    let c = s.json("POST", "/v2/policies", H, &body).await;
    assert_eq!(c.status, 201);
    let id = c.json()["id"].as_str().unwrap().to_string();
    let g = s
        .json("GET", &format!("/v2/policies/{id}"), H, &Value::Null)
        .await
        .json();
    assert_eq!(g["control"]["grant"]["roles"][0]["role_id"], reader);
    assert_eq!(g["resource"]["attributes"][0]["operator"], "stringEquals");
    let v1 = s
        .json("GET", &format!("/v1/policies/{id}"), H, &Value::Null)
        .await
        .json();
    assert_eq!(
        v1["subjects"][0]["attributes"][0]["value"],
        "cloud-object-storage"
    );
    let mut b2 = body.clone();
    b2["description"] = json!("d");
    let r = s
        .json("PUT", &format!("/v2/policies/{id}"), H, &b2)
        .await
        .json();
    assert_eq!(r["description"], "d");
    let l = s.json("GET", "/v2/policies", H, &Value::Null).await.json();
    assert_eq!(l["policies"].as_array().unwrap().len(), 1);
    assert_eq!(
        s.json("DELETE", &format!("/v2/policies/{id}"), H, &Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        s.json("GET", &format!("/v2/policies/{id}"), H, &Value::Null)
            .await
            .status,
        404
    );
}
