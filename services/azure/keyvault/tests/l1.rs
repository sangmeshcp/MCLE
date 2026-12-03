#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/keyvault: Vaults_CreateOrUpdate, Vaults_Get, Vaults_Update, Vaults_Delete, Vaults_ListBySubscription, Vaults_ListByResourceGroup, Vaults_UpdateAccessPolicy, Vaults_CheckNameAvailability, Vaults_GetDeleted, Vaults_ListDeleted, Vaults_PurgeDeleted

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2026-02-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn vaults_policies_and_soft_delete() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_keyvault::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let check = format!("{SUB}/providers/Microsoft.KeyVault/checkNameAvailability");
    let body = json!({"name": "kv1", "type": "Microsoft.KeyVault/vaults"});
    assert_eq!(
        call(&s, "POST", &check, body.clone()).await.json()["nameAvailable"],
        true
    );

    let v = format!("{SUB}/resourceGroups/rg/providers/Microsoft.KeyVault/vaults/kv1");
    let policy = |obj: &str, perms: Value| json!({"tenantId": "t", "objectId": obj, "permissions": {"secrets": perms}});
    let r = call(&s, "PUT", &v, json!({"location": "eastus", "properties": {"tenantId": "t",
        "sku": {"family": "A", "name": "standard"}, "accessPolicies": [policy("a", json!(["Get"]))]}})).await;
    assert!(r.status == 200 || r.status == 201);
    assert_eq!(
        r.json()["properties"]["vaultUri"],
        "https://kv1.vault.azure.net/"
    );
    assert_eq!(r.json()["properties"]["enableSoftDelete"], true);
    assert_eq!(
        call(&s, "POST", &check, body.clone()).await.json()["nameAvailable"],
        false
    );

    let r = call(
        &s,
        "PUT",
        &format!("{v}/accessPolicies/add"),
        json!({"properties": {"accessPolicies": [policy("b", json!(["Set"]))]}}),
    )
    .await;
    assert_eq!(
        r.json()["properties"]["accessPolicies"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    call(
        &s,
        "PUT",
        &format!("{v}/accessPolicies/remove"),
        json!({"properties": {"accessPolicies": [policy("a", json!([]))]}}),
    )
    .await;
    let got = call(&s, "GET", &v, Value::Null).await.json();
    assert_eq!(got["properties"]["accessPolicies"][0]["objectId"], "b");
    let r = call(&s, "PATCH", &v, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    for list in [
        format!("{SUB}/providers/Microsoft.KeyVault/vaults"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.KeyVault/vaults"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "kv1"
        );
    }

    assert!(call(&s, "DELETE", &v, Value::Null).await.status < 300);
    assert_eq!(call(&s, "GET", &v, Value::Null).await.status, 404);
    let deleted = format!("{SUB}/providers/Microsoft.KeyVault/locations/eastus/deletedVaults/kv1");
    let r = call(&s, "GET", &deleted, Value::Null).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["vaultId"], v);
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("{SUB}/providers/Microsoft.KeyVault/deletedVaults"),
            Value::Null
        )
        .await
        .json()["value"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&s, "POST", &check, body.clone()).await.json()["nameAvailable"],
        false
    );
    assert_eq!(
        call(&s, "POST", &format!("{deleted}/purge"), Value::Null)
            .await
            .status,
        202
    );
    assert_eq!(call(&s, "GET", &deleted, Value::Null).await.status, 404);
    assert_eq!(
        call(&s, "POST", &check, body).await.json()["nameAvailable"],
        true
    );
}
