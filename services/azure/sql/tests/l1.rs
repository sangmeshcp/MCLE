#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/sql: Databases_CreateOrUpdate, Databases_Get, Databases_Update, Databases_ListByServer, Databases_Pause, Databases_Resume, Databases_Delete, ReplicationLinks_ListByDatabase, ReplicationLinks_Get, LongTermRetentionPolicies_Get, LongTermRetentionPolicies_CreateOrUpdate, LongTermRetentionPolicies_ListByDatabase, BackupShortTermRetentionPolicies_Get, BackupShortTermRetentionPolicies_CreateOrUpdate, BackupShortTermRetentionPolicies_Update, BackupShortTermRetentionPolicies_ListByDatabase, GeoBackupPolicies_Get, GeoBackupPolicies_CreateOrUpdate, GeoBackupPolicies_List, DatabaseSecurityAlertPolicies_Get, DatabaseSecurityAlertPolicies_CreateOrUpdate, DatabaseSecurityAlertPolicies_ListByDatabase, TransparentDataEncryptions_Get, TransparentDataEncryptions_CreateOrUpdate, TransparentDataEncryptions_ListByDatabase

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SRV: &str = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/rg/providers/Microsoft.Sql/servers/srv";
const V: &str = "?api-version=2025-01-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn databases_and_policies() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_sql::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let server = call(&s, "PUT", SRV, json!({"location": "eastus"})).await;
    assert!(server.status < 300, "server: {}", server.status);
    let db = format!("{SRV}/databases/db1");
    let r = call(
        &s,
        "PUT",
        &db,
        json!({"location": "eastus", "sku": {"name": "S0"}}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["status"], "Online");
    assert_eq!(r.json()["properties"]["currentServiceObjectiveName"], "S0");
    let db_id = r.json()["properties"]["databaseId"].clone();

    let r = call(&s, "PATCH", &db, json!({"sku": {"name": "S1"}})).await;
    assert_eq!(r.json()["properties"]["currentServiceObjectiveName"], "S1");
    assert_eq!(r.json()["properties"]["databaseId"], db_id);
    assert_eq!(
        call(&s, "GET", &format!("{SRV}/databases"), Value::Null)
            .await
            .json()["value"][0]["name"],
        "db1"
    );
    // Only data warehouse databases can be paused.
    let dw = format!("{SRV}/databases/dw");
    let made = json!({"location": "eastus", "sku": {"name": "DW100c"}});
    assert_eq!(call(&s, "PUT", &dw, made).await.status, 201);
    for (action, status) in [("pause", "Paused"), ("resume", "Online")] {
        let r = call(&s, "POST", &format!("{dw}/{action}"), Value::Null).await;
        assert_eq!(r.json()["properties"]["status"], status);
    }

    for (coll, name, field, value) in [
        (
            "backupLongTermRetentionPolicies",
            "default",
            "weeklyRetention",
            json!("P1W"),
        ),
        (
            "backupShortTermRetentionPolicies",
            "default",
            "retentionDays",
            json!(14),
        ),
        ("geoBackupPolicies", "Default", "state", json!("Disabled")),
        (
            "securityAlertPolicies",
            "Default",
            "state",
            json!("Enabled"),
        ),
        (
            "transparentDataEncryption",
            "Current",
            "state",
            json!("Disabled"),
        ),
    ] {
        let item = format!("{db}/{coll}/{name}");
        let r = call(&s, "GET", &item, Value::Null).await;
        assert_eq!(r.status, 200, "{coll}");
        assert_eq!(r.json()["id"], item);
        let r = call(&s, "PUT", &item, json!({"properties": {field: value}})).await;
        assert_eq!(r.status, 200, "{coll}");
        assert_eq!(
            call(&s, "GET", &item, Value::Null).await.json()["properties"][field],
            value
        );
        assert_eq!(
            call(&s, "GET", &format!("{db}/{coll}"), Value::Null)
                .await
                .json()["value"][0]["name"],
            name
        );
    }
    let str_policy = format!("{db}/backupShortTermRetentionPolicies/default");
    let r = call(
        &s,
        "PATCH",
        &str_policy,
        json!({"properties": {"retentionDays": 21}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["retentionDays"], 21);

    let links = call(&s, "GET", &format!("{db}/replicationLinks"), Value::Null).await;
    assert_eq!(links.json()["value"], json!([]));
    assert_eq!(
        call(&s, "GET", &format!("{db}/replicationLinks/x"), Value::Null)
            .await
            .status,
        404
    );

    assert_eq!(call(&s, "DELETE", &db, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &db, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &str_policy, Value::Null).await.status, 404);
}
