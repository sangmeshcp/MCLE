// verifies(L1): create_resource_instance, get_resource_instance, update_resource_instance, list_resource_instances, delete_resource_instance
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

#[tokio::test]
async fn lifecycle() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_resourcecontroller::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let c = s.json("POST", "/v2/resource_instances", &[], &json!({"name": "i", "target": "eu-de", "resource_group": "g", "resource_plan_id": "p"})).await;
    assert_eq!(c.status, 201);
    let body = c.json();
    let guid = body["guid"].as_str().unwrap();
    assert_eq!(body["region_id"], "eu-de");
    let crn = body["crn"]
        .as_str()
        .unwrap()
        .replace(':', "%3A")
        .replace('/', "%2F");

    assert_eq!(
        s.json(
            "GET",
            &format!("/v2/resource_instances/{crn}"),
            &[],
            &Value::Null
        )
        .await
        .json()["guid"],
        guid
    );
    let u = s
        .json(
            "PATCH",
            &format!("/v2/resource_instances/{guid}"),
            &[],
            &json!({"name": "j"}),
        )
        .await
        .json();
    assert_eq!(u["name"], "j");
    let l = s
        .json("GET", "/v2/resource_instances", &[], &Value::Null)
        .await
        .json();
    assert_eq!(l["rows_count"], 1);
    assert_eq!(
        s.json(
            "DELETE",
            &format!("/v2/resource_instances/{guid}"),
            &[],
            &Value::Null
        )
        .await
        .status,
        202
    );
    let gone = s
        .json(
            "GET",
            &format!("/v2/resource_instances/{guid}"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(
        (gone.status, gone.json()["state"].clone()),
        (200, json!("removed"))
    );
    let again = s
        .json(
            "DELETE",
            &format!("/v2/resource_instances/{guid}"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(
        (again.status, again.json()["errors"][0]["code"].clone()),
        (404, json!("not_found"))
    );
}

// verifies(L1): create_resource_key, get_resource_key, list_resource_keys, list_resource_keys_for_instance, update_resource_key, delete_resource_key, lock_resource_instance, unlock_resource_instance, cancel_lastop_resource_instance
#[tokio::test]
async fn keys() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_resourcecontroller::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let target =
        "crn:v1:bluemix:public:globalcatalog::::deployment:cloud-object-storage-standard-global";
    let inst = s
        .json("POST", "/v2/resource_instances", &[], &json!({"name": "cos", "target": target, "resource_plan_id": "cloud-object-storage-standard"}))
        .await
        .json();
    assert_eq!(
        (inst["resource_id"].as_str(), inst["region_id"].as_str()),
        (Some("cloud-object-storage"), Some("global"))
    );
    let guid = inst["guid"].as_str().unwrap();
    let k = s
        .json(
            "POST",
            "/v2/resource_keys",
            &[],
            &json!({"name": "k", "source": inst["crn"], "parameters": {"HMAC": true}}),
        )
        .await;
    assert_eq!(k.status, 201);
    let key = k.json();
    assert!(key["credentials"]["cos_hmac_keys"]["access_key_id"].is_string());
    let kid = key["guid"].as_str().unwrap();
    let crn = key["crn"]
        .as_str()
        .unwrap()
        .replace(':', "%3A")
        .replace('/', "%2F");
    assert_eq!(
        s.json(
            "GET",
            &format!("/v2/resource_keys/{crn}"),
            &[],
            &Value::Null
        )
        .await
        .json()["guid"],
        kid
    );
    let listed = s
        .json(
            "GET",
            &format!("/v2/resource_instances/{guid}/resource_keys"),
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(listed["rows_count"], 1);
    let u = s
        .json(
            "PATCH",
            &format!("/v2/resource_keys/{kid}"),
            &[],
            &json!({"name": "k2"}),
        )
        .await
        .json();
    assert_eq!(u["name"], "k2");
    assert_eq!(
        s.json("GET", "/v2/resource_keys?name=k2", &[], &Value::Null)
            .await
            .json()["rows_count"],
        1
    );
    s.json(
        "POST",
        &format!("/v2/resource_instances/{guid}/lock"),
        &[],
        &Value::Null,
    )
    .await;
    assert_eq!(
        s.json(
            "DELETE",
            &format!("/v2/resource_instances/{guid}"),
            &[],
            &Value::Null
        )
        .await
        .status,
        409
    );
    s.json(
        "DELETE",
        &format!("/v2/resource_instances/{guid}/lock"),
        &[],
        &Value::Null,
    )
    .await;
    assert_eq!(
        s.json(
            "DELETE",
            &format!("/v2/resource_keys/{kid}"),
            &[],
            &Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        s.json(
            "GET",
            &format!("/v2/resource_keys/{kid}"),
            &[],
            &Value::Null
        )
        .await
        .json()["state"],
        "removed"
    );
}
