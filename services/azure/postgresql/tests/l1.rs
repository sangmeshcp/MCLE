#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/postgresql: Servers_CreateOrUpdate, Servers_Get, Servers_Update, Servers_ListBySubscription, Servers_ListByResourceGroup, Servers_Delete, Servers_Start, Servers_Stop, Servers_Restart, Databases_Create, Databases_Get, Databases_ListByServer, Databases_Delete, FirewallRules_CreateOrUpdate, FirewallRules_Get, FirewallRules_ListByServer, FirewallRules_Delete, Configurations_Put, Configurations_Get, Configurations_Update, Configurations_ListByServer, AdministratorsMicrosoftEntra_CreateOrUpdate, AdministratorsMicrosoftEntra_Get, AdministratorsMicrosoftEntra_ListByServer, AdministratorsMicrosoftEntra_Delete

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2026-10-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

async fn settled(s: &TestServer, r: &TestResponse) {
    assert_eq!(r.status, 202);
    let poll = r
        .header("azure-asyncoperation")
        .unwrap()
        .split_once("/_mcle")
        .unwrap()
        .1
        .to_string();
    assert_eq!(
        s.request("GET", &format!("/_mcle{poll}"), &[], "")
            .await
            .json()["status"],
        "Succeeded"
    );
}

#[tokio::test]
async fn flexible_servers_and_children() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_postgresql::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let srv =
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.DBforPostgreSQL/flexibleServers/pg1");
    let r = call(&s, "PUT", &srv, json!({"location": "eastus", "sku": {"name": "Standard_B1ms", "tier": "Burstable"},
        "properties": {"version": "16", "administratorLogin": "admin", "administratorLoginPassword": "secret"}})).await;
    settled(&s, &r).await;
    let g = call(&s, "GET", &srv, Value::Null).await.json();
    assert_eq!(g["properties"]["state"], "Ready");
    assert_eq!(
        g["properties"]["fullyQualifiedDomainName"],
        "pg1.postgres.database.azure.com"
    );
    assert!(g["properties"].get("administratorLoginPassword").is_none());

    let r = call(
        &s,
        "PATCH",
        &srv,
        json!({"properties": {"storage": {"storageSizeGB": 64}}}),
    )
    .await;
    settled(&s, &r).await;
    let g = call(&s, "GET", &srv, Value::Null).await.json();
    assert_eq!(g["properties"]["storage"]["storageSizeGB"], 64);
    assert_eq!(g["properties"]["version"], "16");
    for list in [
        format!("{SUB}/providers/Microsoft.DBforPostgreSQL/flexibleServers"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.DBforPostgreSQL/flexibleServers"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "pg1"
        );
    }
    for (action, state) in [
        ("stop", "Stopped"),
        ("start", "Ready"),
        ("restart", "Ready"),
    ] {
        assert_eq!(
            call(&s, "POST", &format!("{srv}/{action}"), Value::Null)
                .await
                .status,
            202
        );
        assert_eq!(
            call(&s, "GET", &srv, Value::Null).await.json()["properties"]["state"],
            state
        );
    }

    let cfg = format!("{srv}/configurations/azure.extensions");
    let r = call(&s, "GET", &cfg, Value::Null).await;
    assert_eq!(r.json()["properties"]["source"], "system-default");
    settled(
        &s,
        &call(
            &s,
            "PUT",
            &cfg,
            json!({"properties": {"value": "PGCRYPTO", "source": "user-override"}}),
        )
        .await,
    )
    .await;
    assert_eq!(
        call(&s, "GET", &cfg, Value::Null).await.json()["properties"]["value"],
        "PGCRYPTO"
    );
    settled(
        &s,
        &call(
            &s,
            "PATCH",
            &cfg,
            json!({"properties": {"value": "HSTORE"}}),
        )
        .await,
    )
    .await;
    assert_eq!(
        call(&s, "GET", &format!("{srv}/configurations"), Value::Null)
            .await
            .json()["value"][0]["properties"]["value"],
        "HSTORE"
    );

    for (coll, name, body, field) in [
        (
            "databases",
            "app",
            json!({"properties": {"charset": "UTF8"}}),
            "charset",
        ),
        (
            "firewallRules",
            "office",
            json!({"properties": {"startIpAddress": "10.0.0.1", "endIpAddress": "10.0.0.9"}}),
            "endIpAddress",
        ),
        (
            "administrators",
            "00000000-0000-0000-0000-0000000000aa",
            json!({"properties": {"principalType": "User", "principalName": "a@b", "tenantId": "11111111-1111-1111-1111-111111111111"}}),
            "principalName",
        ),
    ] {
        let item = format!("{srv}/{coll}/{name}");
        settled(&s, &call(&s, "PUT", &item, body.clone()).await).await;
        assert_eq!(
            call(&s, "GET", &item, Value::Null).await.json()["properties"][field],
            body["properties"][field]
        );
        assert_eq!(
            call(&s, "GET", &format!("{srv}/{coll}"), Value::Null)
                .await
                .json()["value"][0]["name"],
            name
        );
        settled(&s, &call(&s, "DELETE", &item, Value::Null).await).await;
        assert_eq!(call(&s, "GET", &item, Value::Null).await.status, 404);
    }

    settled(&s, &call(&s, "DELETE", &srv, Value::Null).await).await;
    assert_eq!(call(&s, "GET", &srv, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &cfg, Value::Null).await.status, 404);
}
