#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/storage: StorageAccounts_Create, StorageAccounts_GetProperties, StorageAccounts_Update, StorageAccounts_Delete, StorageAccounts_List, StorageAccounts_ListByResourceGroup, StorageAccounts_CheckNameAvailability, StorageAccounts_ListKeys, StorageAccounts_RegenerateKey, StorageAccounts_GetCustomerInitiatedMigration, BlobServices_GetServiceProperties, BlobServices_SetServiceProperties, BlobServices_List, FileServices_GetServiceProperties, FileServices_SetServiceProperties, FileServices_List, QueueServices_GetServiceProperties, QueueServices_SetServiceProperties, QueueServices_List, TableServices_GetServiceProperties, TableServices_SetServiceProperties, TableServices_List, BlobContainers_Create, BlobContainers_Get, BlobContainers_Update, BlobContainers_Delete, BlobContainers_List

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2025-08-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn accounts_services_and_containers() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_storage::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let check = format!("{SUB}/providers/Microsoft.Storage/checkNameAvailability");
    let name = json!({"name": "acct1", "type": "Microsoft.Storage/storageAccounts"});
    assert_eq!(
        call(&s, "POST", &check, name.clone()).await.json()["nameAvailable"],
        true
    );

    let a = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts/acct1");
    let r = call(
        &s,
        "PUT",
        &a,
        json!({"location": "eastus", "kind": "StorageV2",
        "sku": {"name": "Standard_RAGRS"}, "properties": {"minimumTlsVersion": "TLS1_2"}}),
    )
    .await;
    assert_eq!(r.status, 200);
    let p = r.json()["properties"].clone();
    assert_eq!(
        p["primaryEndpoints"]["blob"],
        "https://acct1.blob.core.windows.net/"
    );
    assert_eq!(p["secondaryLocation"], "westus");
    assert_eq!(
        p["secondaryEndpoints"]["blob"],
        "https://acct1-secondary.blob.core.windows.net/"
    );
    assert_eq!(r.json()["sku"]["tier"], "Standard");
    assert_eq!(
        call(&s, "POST", &check, name).await.json()["nameAvailable"],
        false
    );

    let r = call(
        &s,
        "PATCH",
        &a,
        json!({"sku": {"name": "Standard_LRS"}, "tags": {"env": "dev"}}),
    )
    .await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    assert!(r.json()["properties"].get("secondaryLocation").is_none());
    for list in [
        format!("{SUB}/providers/Microsoft.Storage/storageAccounts"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Storage/storageAccounts"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "acct1"
        );
    }

    let keys = call(&s, "POST", &format!("{a}/listKeys"), Value::Null)
        .await
        .json();
    let key1 = keys["keys"][0]["value"].clone();
    assert_eq!(keys["keys"][1]["keyName"], "key2");
    let r = call(
        &s,
        "POST",
        &format!("{a}/regenerateKey"),
        json!({"keyName": "key1"}),
    )
    .await
    .json();
    assert_ne!(r["keys"][0]["value"], key1);
    assert_eq!(r["keys"][1]["value"], keys["keys"][1]["value"]);
    let m = call(
        &s,
        "GET",
        &format!("{a}/accountMigrations/default"),
        Value::Null,
    )
    .await;
    assert_eq!(m.json()["properties"]["migrationStatus"], "Complete");

    for svc in [
        "blobServices",
        "fileServices",
        "queueServices",
        "tableServices",
    ] {
        let path = format!("{a}/{svc}/default");
        let r = call(&s, "GET", &path, Value::Null).await;
        assert_eq!(r.status, 200, "{svc}");
        assert_eq!(r.json()["properties"]["cors"]["corsRules"], json!([]));
        let rule = json!({"corsRules": [{"allowedOrigins": ["*"], "allowedMethods": ["GET"], "allowedHeaders": ["*"], "exposedHeaders": ["*"], "maxAgeInSeconds": 5}]});
        call(&s, "PUT", &path, json!({"properties": {"cors": rule}})).await;
        assert_eq!(
            call(&s, "GET", &path, Value::Null).await.json()["properties"]["cors"],
            rule
        );
        assert_eq!(
            call(&s, "GET", &format!("{a}/{svc}"), Value::Null)
                .await
                .json()["value"][0]["name"],
            "default"
        );
    }

    let c = format!("{a}/blobServices/default/containers/data");
    let r = call(
        &s,
        "PUT",
        &c,
        json!({"properties": {"metadata": {"k": "v"}}}),
    )
    .await;
    assert!(r.status == 200 || r.status == 201);
    assert_eq!(r.json()["properties"]["publicAccess"], "None");
    assert!(r.json()["properties"]["lastModifiedTime"].is_string());
    let r = call(
        &s,
        "PATCH",
        &c,
        json!({"properties": {"publicAccess": "Blob"}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["publicAccess"], "Blob");
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("{a}/blobServices/default/containers"),
            Value::Null
        )
        .await
        .json()["value"][0]["name"],
        "data"
    );
    assert!(call(&s, "DELETE", &c, Value::Null).await.status < 300);
    assert_eq!(call(&s, "GET", &c, Value::Null).await.status, 404);

    call(&s, "PUT", &c, json!({})).await;
    assert!(call(&s, "DELETE", &a, Value::Null).await.status < 300);
    assert_eq!(call(&s, "GET", &a, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &c, Value::Null).await.status, 404);
}
