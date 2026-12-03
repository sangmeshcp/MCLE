#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/msi: UserAssignedIdentities_CreateOrUpdate, UserAssignedIdentities_Get, UserAssignedIdentities_Update, UserAssignedIdentities_ListBySubscription, UserAssignedIdentities_ListByResourceGroup, UserAssignedIdentities_Delete, FederatedIdentityCredentials_CreateOrUpdate, FederatedIdentityCredentials_Get, FederatedIdentityCredentials_List, FederatedIdentityCredentials_Delete

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2024-11-30";

#[tokio::test]
async fn identities_and_federated_credentials() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_msi::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let id = format!(
        "{SUB}/resourceGroups/rg/providers/Microsoft.ManagedIdentity/userAssignedIdentities/app"
    );
    let call = |m: &'static str, p: String, b: Value| {
        let s = &s;
        async move { s.json(m, &format!("{p}{V}"), &[], &b).await }
    };

    let r = call("PUT", id.clone(), json!({"location": "eastus"})).await;
    assert_eq!(r.status, 201);
    let principal = r.json()["properties"]["principalId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(principal.len(), 36);
    assert_eq!(
        r.json()["properties"]["tenantId"],
        mcle_cloud_azure::DEFAULT_TENANT
    );
    let r = call(
        "PUT",
        id.clone(),
        json!({"location": "eastus", "tags": {"a": "b"}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["principalId"], principal.as_str());
    let r = call("PATCH", id.clone(), json!({"tags": {"c": "d"}})).await;
    assert_eq!(r.json()["tags"], json!({"c": "d"}));
    assert_eq!(
        call("GET", id.clone(), Value::Null).await.json()["properties"]["principalId"],
        principal.as_str()
    );
    for list in [
        format!("{SUB}/providers/Microsoft.ManagedIdentity/userAssignedIdentities"),
        format!(
            "{SUB}/resourceGroups/rg/providers/Microsoft.ManagedIdentity/userAssignedIdentities"
        ),
    ] {
        assert_eq!(
            call("GET", list, Value::Null).await.json()["value"][0]["name"],
            "app"
        );
    }

    let fic = format!("{id}/federatedIdentityCredentials/gh");
    let body = json!({"properties": {"issuer": "https://token.actions.githubusercontent.com", "subject": "repo:o/r:ref:refs/heads/main", "audiences": ["api://AzureADTokenExchange"]}});
    assert_eq!(call("PUT", fic.clone(), body).await.status, 201);
    assert_eq!(
        call("GET", fic.clone(), Value::Null).await.json()["properties"]["subject"],
        "repo:o/r:ref:refs/heads/main"
    );
    assert_eq!(
        call(
            "GET",
            format!("{id}/federatedIdentityCredentials"),
            Value::Null
        )
        .await
        .json()["value"][0]["name"],
        "gh"
    );
    assert_eq!(call("DELETE", fic.clone(), Value::Null).await.status, 200);

    assert_eq!(call("DELETE", id.clone(), Value::Null).await.status, 200);
    assert_eq!(call("GET", id, Value::Null).await.status, 404);
}
