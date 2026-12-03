#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/loganalytics: Workspaces_CreateOrUpdate, Workspaces_Get, Workspaces_Update, Workspaces_List, Workspaces_ListByResourceGroup, Workspaces_Delete, SharedKeys_GetSharedKeys, SharedKeys_Regenerate, DeletedWorkspaces_List, DeletedWorkspaces_ListByResourceGroup

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2025-07-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn workspaces_and_keys() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_loganalytics::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let ws =
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.OperationalInsights/workspaces/law");
    let r = call(
        &s,
        "PUT",
        &ws,
        json!({"location": "eastus", "properties": {"sku": {"name": "PerGB2018"}}}),
    )
    .await;
    assert_eq!(r.status, 201);
    let customer = r.json()["properties"]["customerId"].clone();
    assert!(customer.is_string());

    let r = call(
        &s,
        "PUT",
        &ws,
        json!({"location": "eastus", "properties": {"retentionInDays": 60}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["customerId"], customer);
    let r = call(&s, "PATCH", &ws, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    assert_eq!(
        call(&s, "GET", &ws, Value::Null).await.json()["properties"]["retentionInDays"],
        60
    );
    for list in [
        format!("{SUB}/providers/Microsoft.OperationalInsights/workspaces"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.OperationalInsights/workspaces"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "law"
        );
    }

    let keys = call(&s, "POST", &format!("{ws}/sharedKeys"), Value::Null)
        .await
        .json();
    assert_eq!(keys["primarySharedKey"].as_str().unwrap().len(), 44);
    let again = call(&s, "POST", &format!("{ws}/sharedKeys"), Value::Null)
        .await
        .json();
    assert_eq!(keys, again);
    let rotated = call(
        &s,
        "POST",
        &format!("{ws}/regenerateSharedKey"),
        Value::Null,
    )
    .await
    .json();
    assert_ne!(rotated["primarySharedKey"], keys["primarySharedKey"]);

    assert_eq!(call(&s, "DELETE", &ws, Value::Null).await.status, 200);
    for deleted in [
        format!("{SUB}/providers/Microsoft.OperationalInsights/deletedWorkspaces"),
        format!(
            "{SUB}/resourceGroups/rg/providers/Microsoft.OperationalInsights/deletedWorkspaces"
        ),
    ] {
        assert_eq!(
            call(&s, "GET", &deleted, Value::Null).await.json()["value"],
            json!([])
        );
    }
    assert_eq!(call(&s, "GET", &ws, Value::Null).await.status, 404);
    assert_eq!(
        call(&s, "POST", &format!("{ws}/sharedKeys"), Value::Null)
            .await
            .status,
        404
    );
}
