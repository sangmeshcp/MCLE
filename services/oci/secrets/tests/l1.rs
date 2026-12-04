// verifies(L1): GetSecretBundle, GetSecretBundleByName, ListSecretBundleVersions
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_oci::secrets::{VaultSecrets, SECRET};
use mcle_sdk::{CloudId, Principal, RequestContext, SandboxId, Scope};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";
const VAULT: &str = "ocid1.vault.oc1.us-ashburn-1.v";
const SID: &str = "ocid1.vaultsecret.oc1.us-ashburn-1.s";

fn seed_ctx() -> RequestContext {
    RequestContext {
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
    }
}

/// A secret with versions 1 (PREVIOUS), 2 (CURRENT) and 3 (PENDING, LATEST).
async fn server() -> TestServer {
    TestServer::start(|host| {
        let ctx = seed_ctx();
        let v = VaultSecrets::new(host);
        let body = json!({"id": SID, "compartmentId": T, "vaultId": VAULT, "secretName": "db",
            "metadata": {"owner": "app"}});
        v.ocids
            .create(&ctx, &SECRET, body.as_object().unwrap().clone())
            .unwrap();
        for (content, name, stage) in [
            ("b25l", "v1", "CURRENT"),
            ("dHdv", "v2", "CURRENT"),
            ("dGhyZWU=", "v3", "PENDING"),
        ] {
            v.add(
                &ctx,
                SID,
                &json!({"content": content, "name": name, "stage": stage}),
            )
            .unwrap();
        }
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_secrets::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str) -> TestResponse {
    s.json(
        method,
        &format!("/20190301{path}"),
        &[("opc-client-info", "mcle-test")],
        &Value::Null,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str) -> Value {
    let r = call(s, method, path).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

#[tokio::test]
async fn bundles_by_stage_number_and_name() {
    let s = server().await;
    let cur = ok(&s, "GET", &format!("/secretbundles/{SID}")).await;
    assert_eq!(cur["versionNumber"], 2);
    assert_eq!(cur["versionName"], "v2");
    assert_eq!(cur["stages"], json!(["CURRENT"]));
    assert_eq!(cur["metadata"]["owner"], "app");
    assert_eq!(
        cur["secretBundleContent"],
        json!({"contentType": "BASE64", "content": "dHdv"})
    );
    let pick = |q: &'static str| format!("/secretbundles/{SID}?{q}");
    let get = |q| {
        let s = &s;
        async move { ok(s, "GET", &pick(q)).await["versionNumber"].clone() }
    };
    assert_eq!(get("stage=PREVIOUS").await, 1);
    assert_eq!(get("stage=PENDING").await, 3);
    assert_eq!(get("stage=LATEST").await, 3);
    assert_eq!(get("versionNumber=1").await, 1);
    assert_eq!(get("secretVersionName=v3").await, 3);
    assert_eq!(call(&s, "GET", &pick("versionNumber=9")).await.status, 404);
    assert_eq!(
        call(&s, "GET", "/secretbundles/ocid1.vaultsecret.oc1..nope")
            .await
            .status,
        404
    );

    let by_name = ok(
        &s,
        "POST",
        &format!("/secretbundles/actions/getByName?secretName=db&vaultId={VAULT}&stage=PENDING"),
    )
    .await;
    assert_eq!(by_name["secretId"], SID);
    assert_eq!(by_name["secretBundleContent"]["content"], "dGhyZWU=");
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/secretbundles/actions/getByName?secretName=other&vaultId={VAULT}")
        )
        .await
        .status,
        404
    );

    let versions = ok(&s, "GET", &format!("/secretbundles/{SID}/versions")).await;
    let stages: Vec<Value> = versions
        .as_array()
        .unwrap()
        .iter()
        .map(|v| json!([v["versionNumber"], v["stages"]]))
        .collect();
    assert_eq!(
        stages,
        vec![
            json!([3, ["PENDING", "LATEST"]]),
            json!([2, ["CURRENT"]]),
            json!([1, ["PREVIOUS"]])
        ]
    );
    assert!(versions[0].get("secretBundleContent").is_none());
}
