// verifies(L1): CreateVault, ListVaults, GetVault, UpdateVault, ScheduleVaultDeletion, CancelVaultDeletion, CreateKey, ListKeys, GetKey, UpdateKey, ScheduleKeyDeletion, CancelKeyDeletion, EnableKey, DisableKey, ListKeyVersions, GetKeyVersion, CreateKeyVersion
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180608{path}"),
        &[("opc-client-info", "mcle-test")],
        &body,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_kms::facade(host, &*a)], vec![a])
    })
    .await
}

async fn on(s: &TestServer, host: &str, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180608{path}"),
        &[("host", host), ("opc-client-info", "mcle-test")],
        &body,
    )
    .await
}

#[tokio::test]
async fn vaults_and_keys() {
    let s = server().await;
    let v = ok(
        &s,
        "POST",
        "/vaults",
        json!({"compartmentId": T, "displayName": "v", "vaultType": "DEFAULT"}),
    )
    .await;
    let vid = id(&v);
    assert!(v.get("x-mcle-slug").is_none());
    let mgmt = v["managementEndpoint"]
        .as_str()
        .unwrap()
        .trim_start_matches("https://")
        .to_string();
    assert!(mgmt.ends_with("-management.kms.us-ashburn-1.oraclecloud.com"));
    assert!(ok(
        &s,
        "GET",
        &format!("/vaults?compartmentId={T}"),
        Value::Null
    )
    .await[0]
        .get("x-mcle-slug")
        .is_none());
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/vaults/{vid}"),
            json!({"displayName": "v2"})
        )
        .await["displayName"],
        "v2"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/vaults/{vid}"), Value::Null).await["displayName"],
        "v2"
    );

    let k = on(&s, &mgmt, "POST", "/keys", json!({"compartmentId": T, "displayName": "k", "keyShape": {"algorithm": "AES", "length": 32}})).await;
    assert_eq!(k.status, 200);
    let k = k.json();
    let kid = id(&k);
    assert_eq!(k["vaultId"], vid.as_str());
    assert_eq!(k["lifecycleState"], "ENABLED");
    assert_eq!(
        on(
            &s,
            "other-management.kms.us-ashburn-1.oraclecloud.com",
            "POST",
            "/keys",
            json!({"compartmentId": T})
        )
        .await
        .status,
        404
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "GET",
            &format!("/keys?compartmentId={T}"),
            Value::Null
        )
        .await
        .json()
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "PUT",
            &format!("/keys/{kid}"),
            json!({"displayName": "k2"})
        )
        .await
        .json()["displayName"],
        "k2"
    );
    assert_eq!(
        on(&s, &mgmt, "GET", &format!("/keys/{kid}"), Value::Null)
            .await
            .json()["displayName"],
        "k2"
    );
    let v1 = k["currentKeyVersion"].as_str().unwrap().to_string();
    let v2 = on(
        &s,
        &mgmt,
        "POST",
        &format!("/keys/{kid}/keyVersions"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(
        on(&s, &mgmt, "GET", &format!("/keys/{kid}"), Value::Null)
            .await
            .json()["currentKeyVersion"],
        v2["id"]
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "GET",
            &format!("/keys/{kid}/keyVersions"),
            Value::Null
        )
        .await
        .json()
        .as_array()
        .unwrap()
        .len(),
        2
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "GET",
            &format!("/keys/{kid}/keyVersions/{v1}"),
            Value::Null
        )
        .await
        .json()["keyId"],
        kid.as_str()
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "POST",
            &format!("/keys/{kid}/actions/disable"),
            Value::Null
        )
        .await
        .json()["lifecycleState"],
        "DISABLED"
    );
    assert_eq!(
        on(
            &s,
            &mgmt,
            "POST",
            &format!("/keys/{kid}/actions/enable"),
            Value::Null
        )
        .await
        .json()["lifecycleState"],
        "ENABLED"
    );
    let d = on(
        &s,
        &mgmt,
        "POST",
        &format!("/keys/{kid}/actions/scheduleDeletion"),
        json!({}),
    )
    .await
    .json();
    assert_eq!(d["lifecycleState"], "PENDING_DELETION");
    assert!(d["timeOfDeletion"].as_str().unwrap().starts_with("20"));
    assert_eq!(
        on(
            &s,
            &mgmt,
            "POST",
            &format!("/keys/{kid}/actions/cancelDeletion"),
            Value::Null
        )
        .await
        .json()["lifecycleState"],
        "ENABLED"
    );

    let d = ok(
        &s,
        "POST",
        &format!("/vaults/{vid}/actions/scheduleDeletion"),
        json!({"timeOfDeletion": "2027-01-01T00:00:00.000Z"}),
    )
    .await;
    assert_eq!(d["timeOfDeletion"], "2027-01-01T00:00:00.000Z");
    assert!(d.get("x-mcle-slug").is_none());
    assert_eq!(
        on(&s, &mgmt, "POST", "/keys", json!({"compartmentId": T}))
            .await
            .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "POST",
            &format!("/vaults/{vid}/actions/cancelDeletion"),
            Value::Null
        )
        .await["lifecycleState"],
        "ACTIVE"
    );
}
