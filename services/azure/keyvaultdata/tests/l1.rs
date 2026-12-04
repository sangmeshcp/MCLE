#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/keyvaultdata: SetSecret, GetSecret, UpdateSecret, GetSecrets, GetSecretVersions, DeleteSecret, GetDeletedSecret, GetDeletedSecrets, RecoverDeletedSecret, PurgeDeletedSecret, CreateKey, GetKey, UpdateKey, GetKeys, GetKeyVersions, DeleteKey, GetDeletedKey, GetDeletedKeys, RecoverDeletedKey, PurgeDeletedKey, GetKeyRotationPolicy, UpdateKeyRotationPolicy, GetCurrentSecret, GetCurrentKey, GetCertificateContacts, SetCertificateContacts, DeleteCertificateContacts

use base64::Engine as _;
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const HOST: &str = "kv1.vault.azure.net";
const BASE: &str = "https://kv1.vault.azure.net";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_keyvaultdata::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    let sep = if path.contains('?') { '&' } else { '?' };
    s.json(
        method,
        &format!("{path}{sep}api-version=7.4"),
        &[("host", HOST), ("authorization", "Bearer x")],
        &body,
    )
    .await
}

#[tokio::test]
async fn secrets_versions_and_soft_delete() {
    let s = server().await;
    let r = call(
        &s,
        "PUT",
        "/secrets/db-pass",
        json!({"value": "one", "contentType": "text/plain", "tags": {"a": "b"}}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let first = r.json()["id"].as_str().unwrap().to_string();
    assert!(first.starts_with(&format!("{BASE}/secrets/db-pass/")));
    assert_eq!(r.json()["attributes"]["enabled"], true);
    let r = call(&s, "PUT", "/secrets/db-pass", json!({"value": "two"})).await;
    let second = r.json()["id"].as_str().unwrap().to_string();
    assert_ne!(first, second);

    assert_eq!(
        call(&s, "GET", "/secrets/db-pass/", Value::Null)
            .await
            .json()["value"],
        "two"
    );
    assert_eq!(
        call(&s, "GET", "//secrets/db-pass/", Value::Null)
            .await
            .json()["value"],
        "two"
    );
    let v1 = first.rsplit('/').next().unwrap();
    let r = call(&s, "GET", &format!("/secrets/db-pass/{v1}"), Value::Null).await;
    assert_eq!(r.json()["value"], "one");
    assert_eq!(r.json()["contentType"], "text/plain");

    let r = call(
        &s,
        "PATCH",
        &format!("/secrets/db-pass/{v1}"),
        json!({"attributes": {"enabled": false}, "tags": {"c": "d"}}),
    )
    .await;
    assert_eq!(r.json()["attributes"]["enabled"], false);
    assert!(r.json().get("value").is_none());
    assert_eq!(
        call(&s, "GET", "/secrets/db-pass/versions", Value::Null)
            .await
            .json()["value"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let list = call(&s, "GET", "/secrets", Value::Null).await.json();
    assert_eq!(list["value"][0]["id"], format!("{BASE}/secrets/db-pass"));

    let r = call(&s, "DELETE", "/secrets/db-pass", Value::Null).await;
    assert_eq!(
        r.json()["recoveryId"],
        format!("{BASE}/deletedsecrets/db-pass")
    );
    assert_eq!(
        call(&s, "GET", "/secrets/db-pass/", Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "PUT", "/secrets/db-pass", json!({"value": "x"}))
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "GET", "/deletedsecrets", Value::Null).await.json()["value"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(call(&s, "GET", "/deletedsecrets/db-pass", Value::Null)
        .await
        .json()["deletedDate"]
        .is_i64());
    assert_eq!(
        call(&s, "POST", "/deletedsecrets/db-pass/recover", Value::Null)
            .await
            .status,
        200
    );
    assert_eq!(
        call(&s, "GET", "/secrets/db-pass/", Value::Null)
            .await
            .json()["value"],
        "two"
    );

    call(&s, "DELETE", "/secrets/db-pass", Value::Null).await;
    assert_eq!(
        call(&s, "DELETE", "/deletedsecrets/db-pass", Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", "/deletedsecrets/db-pass", Value::Null)
            .await
            .status,
        404
    );
    assert_eq!(
        call(&s, "PUT", "/secrets/db-pass", json!({"value": "new"}))
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn keys_are_real_and_rotatable() {
    let s = server().await;
    let r = call(
        &s,
        "POST",
        "/keys/k1/create",
        json!({"kty": "RSA", "key_size": 2048}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let key = r.json()["key"].clone();
    assert!(key["kid"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{BASE}/keys/k1/")));
    let n = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(key["n"].as_str().unwrap())
        .unwrap();
    assert_eq!(n.len(), 256);
    assert_eq!(key["e"], "AQAB");
    assert_eq!(key["key_ops"].as_array().unwrap().len(), 6);

    let r = call(
        &s,
        "POST",
        "/keys/ec1/create",
        json!({"kty": "EC", "crv": "P-256", "key_ops": ["sign"]}),
    )
    .await;
    assert_eq!(r.json()["key"]["crv"], "P-256");
    assert_eq!(r.json()["key"]["key_ops"], json!(["sign"]));

    let ver = key["kid"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_string();
    let r = call(
        &s,
        "PATCH",
        &format!("/keys/k1/{ver}"),
        json!({"tags": {"x": "y"}}),
    )
    .await;
    assert_eq!(r.json()["tags"]["x"], "y");
    assert_eq!(
        call(&s, "GET", "/keys/k1/", Value::Null).await.json()["key"]["n"],
        key["n"]
    );
    assert_eq!(
        call(&s, "GET", "/keys", Value::Null).await.json()["value"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&s, "GET", "/keys/k1/versions", Value::Null)
            .await
            .json()["value"][0]["kid"],
        key["kid"]
    );

    let p = call(&s, "GET", "/keys/k1/rotationpolicy", Value::Null)
        .await
        .json();
    assert_eq!(p["lifetimeActions"][0]["action"]["type"], "Notify");
    let p = call(&s, "PUT", "/keys/k1/rotationpolicy", json!({"lifetimeActions": [{"trigger": {"timeAfterCreate": "P30D"}, "action": {"type": "Rotate"}}], "attributes": {"expiryTime": "P90D"}})).await.json();
    assert_eq!(p["attributes"]["expiryTime"], "P90D");
    assert_eq!(
        call(&s, "GET", "/keys/k1/rotationpolicy", Value::Null)
            .await
            .json()["lifetimeActions"][0]["action"]["type"],
        "Rotate"
    );

    assert_eq!(
        call(&s, "DELETE", "/keys/k1", Value::Null).await.json()["recoveryId"],
        format!("{BASE}/deletedkeys/k1")
    );
    assert_eq!(
        call(&s, "GET", "/deletedkeys", Value::Null).await.json()["value"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&s, "GET", "/deletedkeys/k1", Value::Null).await.status,
        200
    );
    assert_eq!(
        call(&s, "POST", "/deletedkeys/k1/recover", Value::Null)
            .await
            .status,
        200
    );
    call(&s, "DELETE", "/keys/k1", Value::Null).await;
    assert_eq!(
        call(&s, "DELETE", "/deletedkeys/k1", Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(call(&s, "GET", "/keys/k1/", Value::Null).await.status, 404);
}

#[tokio::test]
async fn certificate_contacts() {
    let s = server().await;
    let path = "/certificates/contacts";
    assert_eq!(call(&s, "GET", path, Value::Null).await.status, 404);
    let contacts = json!({"contacts": [{"email": "ops@example.com", "name": "Ops"}]});
    let r = call(&s, "PUT", path, contacts.clone()).await;
    assert_eq!(r.json()["id"], format!("{BASE}/certificates/contacts"));
    assert_eq!(
        call(&s, "GET", path, Value::Null).await.json()["contacts"],
        contacts["contacts"]
    );
    assert_eq!(call(&s, "DELETE", path, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", path, Value::Null).await.status, 404);
}

#[tokio::test]
async fn unauthenticated_requests_get_a_challenge() {
    let s = server().await;
    let r = s
        .json(
            "GET",
            "/secrets/x?api-version=7.4",
            &[("host", HOST)],
            &Value::Null,
        )
        .await;
    assert_eq!(r.status, 401);
    assert!(r
        .header("www-authenticate")
        .unwrap()
        .contains("resource=\"https://vault.azure.net\""));
}

#[tokio::test]
async fn secrets_from_old_snapshots_are_kept() {
    use mcle_engine_crud::CrudEngine;
    use mcle_sdk::{CrudTarget, SandboxId};
    let s = server().await;
    let crud = CrudEngine::new(s.gateway().host());
    let sb = SandboxId::default();
    let version = |v: &str, value: &str, enabled: bool| json!({"version": v, "value": value, "attributes": {"enabled": enabled, "created": 1_700_000_000, "updated": 1_700_000_000}});
    for (name, deleted) in [
        ("old", Value::Null),
        (
            "binned",
            json!({"deletedDate": 1_700_000_000, "scheduledPurgeDate": 4_000_000_000_i64}),
        ),
    ] {
        let t = CrudTarget {
            id: format!("vault:kv1/secrets/{name}"),
            name: name.into(),
            parent: "vault:kv1/secrets/".into(),
        };
        let mut body = json!({"name": name, "versions": [version("aa", "one", true), version("bb", "two", false)]});
        if !deleted.is_null() {
            body["deleted"] = deleted;
        }
        crud.create(&sb, "kv_secret", &t, body).unwrap();
    }
    let r = call(&s, "GET", "/secrets/old/aa", Value::Null).await;
    assert_eq!(r.json()["value"], "one");
    assert_eq!(
        call(&s, "GET", "/secrets/old", Value::Null).await.status,
        403
    );
    let v = call(&s, "GET", "/secrets/old/versions", Value::Null).await;
    assert_eq!(v.json()["value"].as_array().unwrap().len(), 2);
    let d = call(&s, "GET", "/deletedsecrets/binned", Value::Null).await;
    assert_eq!(d.json()["scheduledPurgeDate"], 4_000_000_000_i64);
    assert!(crud
        .get(&sb, "kv_secret", "vault:kv1/secrets/old")
        .unwrap()
        .body
        .get("versions")
        .is_none());
}
