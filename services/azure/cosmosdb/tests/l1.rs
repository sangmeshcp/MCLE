#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/cosmosdb: DatabaseAccounts_CheckNameExists, DatabaseAccounts_CreateOrUpdate, DatabaseAccounts_Get, DatabaseAccounts_Update, DatabaseAccounts_List, DatabaseAccounts_ListByResourceGroup, DatabaseAccounts_ListKeys, DatabaseAccounts_ListReadOnlyKeys, DatabaseAccounts_GetReadOnlyKeys, DatabaseAccounts_ListConnectionStrings, DatabaseAccounts_RegenerateKey, DatabaseAccounts_Delete, SqlResources_CreateUpdateSqlDatabase, SqlResources_GetSqlDatabase, SqlResources_ListSqlDatabases, SqlResources_DeleteSqlDatabase, SqlResources_CreateUpdateSqlContainer, SqlResources_GetSqlContainer, SqlResources_ListSqlContainers, SqlResources_DeleteSqlContainer

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2024-08-15";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn accounts_databases_and_containers() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_cosmosdb::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let check = "/providers/Microsoft.DocumentDB/databaseAccountNames/acct1";
    assert_eq!(call(&s, "HEAD", check, Value::Null).await.status, 404);

    let a =
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.DocumentDB/databaseAccounts/acct1");
    let r = call(
        &s,
        "PUT",
        &a,
        json!({"location": "eastus", "properties": {"databaseAccountOfferType": "Standard",
        "locations": [{"locationName": "eastus", "failoverPriority": 0}]}}),
    )
    .await;
    assert_eq!(r.status, 200);
    let p = &r.json()["properties"];
    assert_eq!(
        p["documentEndpoint"],
        "https://acct1.documents.azure.com:443/"
    );
    assert_eq!(p["writeLocations"][0]["id"], "acct1-eastus");
    assert_eq!(call(&s, "HEAD", check, Value::Null).await.status, 200);

    let r = call(
        &s,
        "PATCH",
        &a,
        json!({"properties": {"consistencyPolicy": {"defaultConsistencyLevel": "Strong"}}}),
    )
    .await;
    assert_eq!(
        r.json()["properties"]["consistencyPolicy"]["defaultConsistencyLevel"],
        "Strong"
    );
    assert_eq!(
        call(&s, "GET", &a, Value::Null).await.json()["properties"]["readLocations"][0]
            ["locationName"],
        "eastus"
    );
    for list in [
        format!("{SUB}/providers/Microsoft.DocumentDB/databaseAccounts"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.DocumentDB/databaseAccounts"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "acct1"
        );
    }

    let keys = call(&s, "POST", &format!("{a}/listKeys"), Value::Null)
        .await
        .json();
    let ro = call(&s, "POST", &format!("{a}/readonlykeys"), Value::Null)
        .await
        .json();
    assert_eq!(
        ro["primaryReadonlyMasterKey"],
        keys["primaryReadonlyMasterKey"]
    );
    let ro = call(&s, "GET", &format!("{a}/readonlykeys"), Value::Null)
        .await
        .json();
    assert_eq!(
        ro["secondaryReadonlyMasterKey"],
        keys["secondaryReadonlyMasterKey"]
    );
    let cs = call(
        &s,
        "POST",
        &format!("{a}/listConnectionStrings"),
        Value::Null,
    )
    .await
    .json();
    assert_eq!(
        cs["connectionStrings"][0]["connectionString"],
        format!(
            "AccountEndpoint=https://acct1.documents.azure.com:443/;AccountKey={};",
            keys["primaryMasterKey"].as_str().unwrap()
        )
    );
    let r = call(
        &s,
        "POST",
        &format!("{a}/regenerateKey"),
        json!({"keyKind": "primary"}),
    )
    .await;
    assert_eq!(r.status, 200);
    let rotated = call(&s, "POST", &format!("{a}/listKeys"), Value::Null)
        .await
        .json();
    assert_ne!(rotated["primaryMasterKey"], keys["primaryMasterKey"]);
    assert_eq!(rotated["secondaryMasterKey"], keys["secondaryMasterKey"]);

    let db = format!("{a}/sqlDatabases/db1");
    let r = call(
        &s,
        "PUT",
        &db,
        json!({"properties": {"resource": {"id": "db1"}, "options": {}}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["resource"]["id"], "db1");
    assert_eq!(
        call(&s, "GET", &format!("{a}/sqlDatabases"), Value::Null)
            .await
            .json()["value"][0]["name"],
        "db1"
    );
    let c = format!("{db}/containers/c1");
    let r = call(&s, "PUT", &c, json!({"properties": {"resource": {"id": "c1", "partitionKey": {"paths": ["/id"], "kind": "Hash"}}}})).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        call(&s, "GET", &c, Value::Null).await.json()["properties"]["resource"]["partitionKey"]
            ["paths"][0],
        "/id"
    );
    assert_eq!(
        call(&s, "GET", &format!("{db}/containers"), Value::Null)
            .await
            .json()["value"][0]["name"],
        "c1"
    );
    assert_eq!(call(&s, "DELETE", &c, Value::Null).await.status, 204);
    assert_eq!(call(&s, "DELETE", &db, Value::Null).await.status, 204);
    assert_eq!(call(&s, "GET", &db, Value::Null).await.status, 404);

    assert_eq!(call(&s, "DELETE", &a, Value::Null).await.status, 204);
    assert_eq!(call(&s, "GET", &a, Value::Null).await.status, 404);
    assert_eq!(call(&s, "HEAD", check, Value::Null).await.status, 404);
}
