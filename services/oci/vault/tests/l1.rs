// verifies(L1): CreateSecret, ListSecrets, GetSecret, UpdateSecret, ScheduleSecretDeletion, CancelSecretDeletion, ListSecretVersions, GetSecretVersion, ScheduleSecretVersionDeletion, CancelSecretVersionDeletion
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

use mcle_cloud_oci::ocid::{Kind, Ocids};
use mcle_sdk::{CloudId, Principal, RequestContext, SandboxId, Scope};

const VAULT: &str = "ocid1.vault.oc1.us-ashburn-1.v";
const KEY: &str = "ocid1.key.oc1.us-ashburn-1.k";

/// A server whose store already holds the Key Management vault and key secrets refer to.
async fn server() -> TestServer {
    TestServer::start(|host| {
        let ctx = RequestContext {
            request_id: "seed".into(),
            sandbox: SandboxId::default_id(),
            cloud: CloudId::OCI,
            service: "kms".into(),
            op: "seed".into(),
            principal: Principal::anonymous(),
            scope: Scope::Oci {
                tenancy: T.into(),
                compartment: T.into(),
                region: "us-ashburn-1".into(),
            },
            public_base_url: String::new(),
            protocol: String::new(),
            api_version: None,
        };
        let o = Ocids::new(host);
        for (id, kind) in [
            (
                VAULT,
                Kind::new("Vault", "Vaults", "vaultId", "vault", "ACTIVE"),
            ),
            (KEY, Kind::new("Key", "Keys", "keyId", "key", "ENABLED")),
        ] {
            let body = json!({"id": id, "compartmentId": T});
            o.create(&ctx, &kind, body.as_object().unwrap().clone())
                .unwrap();
        }
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_vault::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn secrets_and_versions() {
    let s = server().await;
    let new = |name: &str, vault: &str| {
        json!({"compartmentId": T, "vaultId": vault, "keyId": KEY, "secretName": name,
        "secretContent": {"contentType": "BASE64", "content": "czNjcmV0", "name": "v1"}})
    };
    assert_eq!(
        call(&s, "POST", "/secrets", new("db", "ocid1.vault.oc1..nope"))
            .await
            .status,
        404
    );
    let sec = ok(&s, "POST", "/secrets", new("db", VAULT)).await;
    let sid = id(&sec);
    assert_eq!(sec["currentVersionNumber"], 1);
    assert!(sec.get("secretContent").is_none());
    assert_eq!(
        call(&s, "POST", "/secrets", new("db", VAULT)).await.status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/secrets?compartmentId={T}&vaultId={VAULT}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    let u = ok(
        &s,
        "PUT",
        &format!("/secrets/{sid}"),
        json!({"description": "d", "secretContent": {"contentType": "BASE64", "content": "bmV3"}}),
    )
    .await;
    assert_eq!(u["currentVersionNumber"], 2);
    assert_eq!(
        ok(&s, "GET", &format!("/secrets/{sid}"), Value::Null).await["description"],
        "d"
    );
    let versions = ok(&s, "GET", &format!("/secrets/{sid}/versions"), Value::Null).await;
    assert_eq!(versions.as_array().unwrap().len(), 2);
    assert!(versions[0].get("x-mcle-content").is_none());
    assert_eq!(
        ok(&s, "GET", &format!("/secrets/{sid}/version/1"), Value::Null).await["stages"],
        json!(["PREVIOUS"])
    );
    assert_eq!(
        ok(&s, "GET", &format!("/secrets/{sid}/version/2"), Value::Null).await["stages"],
        json!(["CURRENT", "LATEST"])
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/secrets/{sid}/actions/scheduleDeletion"),
            json!({"timeOfDeletion": "2027-01-01T00:00:00.000Z"})
        )
        .await
        .status,
        200
    );
    let g = ok(&s, "GET", &format!("/secrets/{sid}"), Value::Null).await;
    assert_eq!(g["lifecycleState"], "PENDING_DELETION");
    assert_eq!(g["timeOfDeletion"], "2027-01-01T00:00:00.000Z");
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/secrets/{sid}/actions/cancelDeletion"),
            Value::Null
        )
        .await
        .status,
        200
    );
    assert_eq!(
        ok(&s, "GET", &format!("/secrets/{sid}"), Value::Null).await["lifecycleState"],
        "ACTIVE"
    );
}

#[tokio::test]
async fn stages_promotion_and_version_deletion() {
    let s = server().await;
    let sec = ok(
        &s,
        "POST",
        "/secrets",
        json!({"compartmentId": T, "vaultId": VAULT, "keyId": KEY, "secretName": "api",
            "secretContent": {"contentType": "BASE64", "content": "b25l", "name": "one"}}),
    )
    .await;
    let sid = id(&sec);
    let put = |body: Value| {
        let (s, sid) = (&s, sid.clone());
        async move { call(s, "PUT", &format!("/secrets/{sid}"), body).await }
    };
    let pending = put(json!({"secretContent": {"contentType": "BASE64", "content": "dHdv", "name": "two", "stage": "PENDING"}})).await;
    assert_eq!(pending.status, 200);
    assert_eq!(pending.json()["currentVersionNumber"], 1);
    let stages = |v: Value| -> Vec<Value> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|v| json!([v["versionNumber"], v["stages"]]))
            .collect()
    };
    let list = || {
        let (s, sid) = (&s, sid.clone());
        async move { stages(ok(s, "GET", &format!("/secrets/{sid}/versions"), Value::Null).await) }
    };
    assert_eq!(
        list().await,
        vec![json!([2, ["PENDING", "LATEST"]]), json!([1, ["CURRENT"]])]
    );
    assert_eq!(
        put(json!({"secretContent": {"content": "eA==", "name": "one"}}))
            .await
            .status,
        409
    );
    assert_eq!(
        put(json!({"secretContent": {"content": "eA==", "stage": "PREVIOUS"}}))
            .await
            .status,
        400
    );

    let promoted = put(json!({"currentVersionNumber": 2})).await;
    assert_eq!(promoted.json()["currentVersionNumber"], 2);
    assert_eq!(
        list().await,
        vec![json!([2, ["CURRENT", "LATEST"]]), json!([1, ["PREVIOUS"]])]
    );
    put(json!({"secretContent": {"content": "dGhyZWU="}})).await;
    assert_eq!(
        list().await,
        vec![
            json!([3, ["CURRENT", "LATEST"]]),
            json!([2, ["PREVIOUS"]]),
            json!([1, ["DEPRECATED"]])
        ]
    );

    let action = |n: u32, what: &'static str, body: Value| {
        let (s, sid) = (&s, sid.clone());
        async move {
            call(
                s,
                "POST",
                &format!("/secrets/{sid}/version/{n}/actions/{what}"),
                body,
            )
            .await
            .status
        }
    };
    let when = json!({"timeOfDeletion": "2030-01-01T00:00:00.000Z"});
    assert_eq!(action(3, "scheduleDeletion", when.clone()).await, 400);
    assert_eq!(action(1, "scheduleDeletion", when.clone()).await, 200);
    let v1 = ok(&s, "GET", &format!("/secrets/{sid}/version/1"), Value::Null).await;
    assert_eq!(v1["timeOfDeletion"], "2030-01-01T00:00:00.000Z");
    assert_eq!(action(1, "cancelDeletion", Value::Null).await, 200);
    let v1 = ok(&s, "GET", &format!("/secrets/{sid}/version/1"), Value::Null).await;
    assert_eq!(v1["timeOfDeletion"], Value::Null);
    assert_eq!(
        action(
            1,
            "scheduleDeletion",
            json!({"timeOfDeletion": "2020-01-01T00:00:00Z"})
        )
        .await,
        200
    );
    assert_eq!(list().await.len(), 2);
    assert_eq!(
        call(&s, "GET", &format!("/secrets/{sid}/version/1"), Value::Null)
            .await
            .status,
        404
    );

    let del = |body: Value| {
        let (s, sid) = (&s, sid.clone());
        async move {
            call(
                s,
                "POST",
                &format!("/secrets/{sid}/actions/scheduleDeletion"),
                body,
            )
            .await
            .status
        }
    };
    assert_eq!(del(Value::Null).await, 200);
    let g = ok(&s, "GET", &format!("/secrets/{sid}"), Value::Null).await;
    assert_eq!(g["lifecycleState"], "PENDING_DELETION");
    assert!(g["timeOfDeletion"].is_string());
    assert_eq!(del(Value::Null).await, 409);
    assert_eq!(put(json!({"description": "x"})).await.status, 409);
    call(
        &s,
        "POST",
        &format!("/secrets/{sid}/actions/cancelDeletion"),
        Value::Null,
    )
    .await;
    assert_eq!(
        del(json!({"timeOfDeletion": "2020-01-01T00:00:00Z"})).await,
        200
    );
    assert_eq!(
        ok(&s, "GET", &format!("/secrets/{sid}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
    assert_eq!(list().await.len(), 0);
}

#[tokio::test]
async fn versions_from_old_snapshots_are_kept() {
    let sid = "ocid1.vaultsecret.oc1.us-ashburn-1.old";
    let s = TestServer::start(|host| {
        let ctx = RequestContext {
            request_id: "seed".into(),
            sandbox: SandboxId::default_id(),
            cloud: CloudId::OCI,
            service: "vault".into(),
            op: "seed".into(),
            principal: Principal::anonymous(),
            scope: Scope::Oci {
                tenancy: T.into(),
                compartment: T.into(),
                region: "us-ashburn-1".into(),
            },
            public_base_url: String::new(),
            protocol: String::new(),
            api_version: None,
        };
        let o = Ocids::new(host);
        let secret = json!({"id": sid, "compartmentId": T, "vaultId": VAULT, "secretName": "old",
            "currentVersionNumber": 2});
        o.create(
            &ctx,
            &Kind::new("Secret", "Secrets", "secretId", "vaultsecret", "ACTIVE"),
            secret.as_object().unwrap().clone(),
        )
        .unwrap();
        let old = Kind::new(
            "SecretVersion",
            "SecretVersions",
            "secretVersionNumber",
            "secretversion",
            "CURRENT",
        );
        for (n, stages, content) in [
            (1, json!(["PREVIOUS"]), "b25l"),
            (2, json!(["CURRENT", "LATEST"]), "dHdv"),
        ] {
            let v = json!({"id": format!("{sid}/{n}"), "secretId": sid, "versionNumber": n,
                "compartmentId": T, "name": null, "stages": stages, "contentType": "BASE64",
                "x-mcle-content": content});
            o.create(&ctx, &old, v.as_object().unwrap().clone())
                .unwrap();
        }
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_vault::facade(host, &*a)], vec![a])
    })
    .await;
    let versions = ok(&s, "GET", &format!("/secrets/{sid}/versions"), Value::Null).await;
    let got: Vec<Value> = versions
        .as_array()
        .unwrap()
        .iter()
        .map(|v| json!([v["versionNumber"], v["stages"]]))
        .collect();
    assert_eq!(
        got,
        vec![json!([2, ["CURRENT", "LATEST"]]), json!([1, ["PREVIOUS"]])]
    );
    let u = ok(
        &s,
        "PUT",
        &format!("/secrets/{sid}"),
        json!({"secretContent": {"content": "dGhyZWU="}}),
    )
    .await;
    assert_eq!(u["currentVersionNumber"], 3);
}
