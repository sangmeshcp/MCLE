// verifies(L1): create_key, list_keys, get_key, get_key_metadata, patch_key, delete_key, key_action, list_key_registrations
// verifies(L1): list_key_rings, create_key_ring, delete_key_ring
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::{NS, RESOURCE_INSTANCE};
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const GUID: &str = "0f1e2d3c-0000-4000-8000-00000000c0de";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let instance = json!({"guid": GUID, "resource_id": "kms", "state": "active", "region_id": "us-south",
            "created_at": "2026-01-01T00:00:00Z", "created_by": "mcle"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), &format!("{}/{GUID}", RESOURCE_INSTANCE.key), &instance)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_kms::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(
    s: &TestServer,
    method: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: Value,
) -> TestResponse {
    let mut h = vec![
        ("host", "us-south.kms.cloud.ibm.com"),
        ("bluemix-instance", GUID),
    ];
    h.extend_from_slice(extra);
    s.json(method, path, &h, &body).await
}

fn key_body(name: &str, extractable: bool) -> Value {
    json!({"metadata": {"collectionType": "application/vnd.ibm.kms.key+json", "collectionTotal": 1},
        "resources": [{"type": "application/vnd.ibm.kms.key+json", "name": name, "extractable": extractable}]})
}

#[tokio::test]
async fn keys_and_rings() {
    let s = server().await;
    let none = s
        .json(
            "GET",
            "/api/v2/keys",
            &[
                ("host", "us-south.kms.cloud.ibm.com"),
                ("bluemix-instance", "nope"),
            ],
            &Value::Null,
        )
        .await;
    assert_eq!(none.status, 404);

    assert_eq!(
        call(&s, "POST", "/api/v2/key_rings/ring-1", &[], Value::Null)
            .await
            .status,
        201
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/key_rings/ring-1", &[], Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "POST", "/api/v2/key_rings/x", &[], Value::Null)
            .await
            .status,
        400
    );
    let rings = call(&s, "GET", "/api/v2/key_rings", &[], Value::Null)
        .await
        .json();
    assert_eq!(rings["metadata"]["collectionTotal"], 2);

    let root = call(
        &s,
        "POST",
        "/api/v2/keys",
        &[("x-kms-key-ring", "ring-1")],
        key_body("root", false),
    )
    .await;
    assert_eq!(root.status, 201, "{}", root.text());
    let root = root.json()["resources"][0].clone();
    let id = root["id"].as_str().unwrap().to_string();
    assert_eq!(root["keyRingID"], "ring-1");
    assert!(root["crn"]
        .as_str()
        .unwrap()
        .ends_with(&format!(":{GUID}:key:{id}")));
    assert_eq!(
        call(
            &s,
            "POST",
            "/api/v2/keys",
            &[("x-kms-key-ring", "nope")],
            key_body("x", false)
        )
        .await
        .status,
        404
    );

    let std = call(&s, "POST", "/api/v2/keys", &[], key_body("std", true))
        .await
        .json()["resources"][0]
        .clone();
    let sid = std["id"].as_str().unwrap();
    assert!(std.get("payload").is_none());
    let got = call(&s, "GET", &format!("/api/v2/keys/{sid}"), &[], Value::Null)
        .await
        .json();
    assert!(got["resources"][0]["payload"].is_string());
    let meta = call(
        &s,
        "GET",
        &format!("/api/v2/keys/{sid}/metadata"),
        &[],
        Value::Null,
    )
    .await
    .json();
    assert!(meta["resources"][0].get("payload").is_none());
    assert_eq!(
        call(&s, "GET", "/api/v2/keys", &[], Value::Null)
            .await
            .json()["metadata"]["collectionTotal"],
        2
    );

    let wrapped = call(
        &s,
        "POST",
        &format!("/api/v2/keys/{id}/actions/wrap"),
        &[],
        json!({"plaintext": "aGVsbG8="}),
    )
    .await
    .json();
    let ct = wrapped["ciphertext"].as_str().unwrap();
    let un = call(
        &s,
        "POST",
        &format!("/api/v2/keys/{id}/actions/unwrap"),
        &[],
        json!({"ciphertext": ct}),
    )
    .await
    .json();
    assert_eq!(un["plaintext"], "aGVsbG8=");
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/api/v2/keys/{sid}/actions/unwrap"),
            &[],
            json!({"ciphertext": ct})
        )
        .await
        .status,
        400
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/api/v2/keys/{id}/actions/rotate"),
            &[],
            json!({})
        )
        .await
        .status,
        204
    );
    assert!(
        call(&s, "GET", &format!("/api/v2/keys/{id}"), &[], Value::Null)
            .await
            .json()["resources"][0]["lastRotateDate"]
            .is_string()
    );
    let regs = call(
        &s,
        "GET",
        &format!("/api/v2/keys/{id}/registrations"),
        &[],
        Value::Null,
    )
    .await
    .json();
    assert_eq!(regs["resources"], json!([]));

    assert_eq!(
        call(&s, "DELETE", "/api/v2/key_rings/ring-1", &[], Value::Null)
            .await
            .status,
        409
    );
    let moved = call(
        &s,
        "PATCH",
        &format!("/api/v2/keys/{id}"),
        &[],
        json!({"keyRingID": "default"}),
    )
    .await
    .json();
    assert_eq!(moved["resources"][0]["keyRingID"], "default");
    assert_eq!(
        call(&s, "DELETE", "/api/v2/key_rings/ring-1", &[], Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", "/api/v2/key_rings/default", &[], Value::Null)
            .await
            .status,
        409
    );

    let del = call(
        &s,
        "DELETE",
        &format!("/api/v2/keys/{id}"),
        &[("prefer", "return=representation")],
        Value::Null,
    )
    .await
    .json();
    assert_eq!(del["resources"][0]["state"], 5);
    assert_eq!(
        call(&s, "GET", &format!("/api/v2/keys/{id}"), &[], Value::Null)
            .await
            .json()["resources"][0]["state"],
        5
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/api/v2/keys/{id}"),
            &[],
            Value::Null
        )
        .await
        .status,
        409
    );
    assert_eq!(
        call(&s, "GET", "/api/v2/keys", &[], Value::Null)
            .await
            .json()["metadata"]["collectionTotal"],
        1
    );
    assert_eq!(
        call(&s, "GET", "/api/v2/keys/nope", &[], Value::Null)
            .await
            .status,
        404
    );
}
