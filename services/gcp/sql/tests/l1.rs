#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): sql.instances.insert, sql.instances.get, sql.instances.list, sql.instances.patch, sql.instances.update, sql.instances.delete, sql.instances.restart, sql.databases.insert, sql.databases.get, sql.databases.list, sql.databases.patch, sql.databases.update, sql.databases.delete, sql.users.insert, sql.users.get, sql.users.list, sql.users.update, sql.users.delete, sql.operations.get, sql.operations.list, sql.tiers.list

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_sql::facade(host, &*a)], vec![a])
    })
    .await
}

const P: &str = "/sql/v1beta4/projects/p";

async fn call(s: &TestServer, m: &str, path: &str, body: Value) -> Value {
    let r = s.json(m, &format!("{P}/{path}"), &[], &body).await;
    assert!(r.status < 300, "{m} {path}: {} {}", r.status, r.json());
    r.json()
}

#[tokio::test]
async fn instances_databases_users() {
    let s = server().await;
    let op = call(&s, "POST", "instances", json!({"name": "db", "databaseVersion": "POSTGRES_15", "region": "us-central1", "settings": {"tier": "db-custom-1-3840", "userLabels": {"a": "b"}}})).await;
    assert_eq!(op["status"], "DONE");
    assert_eq!(op["operationType"], "CREATE");
    let name = op["name"].as_str().unwrap();
    assert_eq!(
        call(&s, "GET", &format!("operations/{name}"), Value::Null).await["targetId"],
        "db"
    );
    assert!(!call(&s, "GET", "operations", Value::Null).await["items"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        s.json(
            "POST",
            &format!("{P}/instances"),
            &[],
            &json!({"name": "db"})
        )
        .await
        .status,
        409
    );
    let i = call(&s, "GET", "instances/db", Value::Null).await;
    assert_eq!(i["state"], "RUNNABLE");
    assert_eq!(i["connectionName"], "p:us-central1:db");
    assert_eq!(i["settings"]["tier"], "db-custom-1-3840");
    assert_eq!(i["settings"]["ipConfiguration"]["ipv4Enabled"], true);
    assert_eq!(
        i["settings"]["backupConfiguration"]["binaryLogEnabled"],
        false
    );

    call(
        &s,
        "PATCH",
        "instances/db",
        json!({"settings": {"userLabels": {"x": "y"}}}),
    )
    .await;
    let i = call(&s, "GET", "instances", Value::Null).await["items"][0].clone();
    assert_eq!(i["settings"]["userLabels"], json!({"x": "y"}));
    assert_eq!(i["settings"]["tier"], "db-custom-1-3840");
    assert_eq!(i["settings"]["settingsVersion"], "2");
    call(
        &s,
        "PUT",
        "instances/db",
        json!({"settings": {"tier": "db-g1-small"}}),
    )
    .await;
    let i = call(&s, "GET", "instances/db", Value::Null).await;
    assert_eq!(i["settings"]["tier"], "db-g1-small");
    assert!(i["settings"]["userLabels"].is_null());
    assert_eq!(
        call(&s, "POST", "instances/db/restart", json!({})).await["operationType"],
        "RESTART"
    );
    assert_eq!(
        call(&s, "GET", "tiers", Value::Null).await["items"][0]["tier"],
        "db-f1-micro"
    );

    call(&s, "POST", "instances/db/databases", json!({"name": "app"})).await;
    assert_eq!(
        call(&s, "GET", "instances/db/databases/app", Value::Null).await["charset"],
        "UTF8"
    );
    call(
        &s,
        "PATCH",
        "instances/db/databases/app",
        json!({"collation": "C"}),
    )
    .await;
    call(
        &s,
        "PUT",
        "instances/db/databases/app",
        json!({"charset": "UTF8"}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "instances/db/databases", Value::Null).await["items"][0]["collation"],
        "C"
    );

    call(
        &s,
        "POST",
        "instances/db/users",
        json!({"name": "u", "password": "secret"}),
    )
    .await;
    let u = call(&s, "GET", "instances/db/users/u", Value::Null).await;
    assert_eq!(u["type"], "BUILT_IN");
    assert!(u["password"].is_null());
    call(
        &s,
        "PUT",
        "instances/db/users?name=u",
        json!({"name": "u", "password": "new", "passwordPolicy": {"allowedFailedAttempts": 3}}),
    )
    .await;
    assert_eq!(
        call(&s, "GET", "instances/db/users", Value::Null).await["items"][0]["passwordPolicy"]
            ["allowedFailedAttempts"],
        3
    );
    call(&s, "DELETE", "instances/db/users?name=u", Value::Null).await;
    assert_eq!(
        s.json(
            "GET",
            &format!("{P}/instances/db/users/u"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );
    call(&s, "DELETE", "instances/db/databases/app", Value::Null).await;
    assert_eq!(
        s.json(
            "GET",
            &format!("{P}/instances/db/databases/app"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );

    call(
        &s,
        "PATCH",
        "instances/db",
        json!({"settings": {"deletionProtectionEnabled": true}}),
    )
    .await;
    assert_eq!(
        s.json("DELETE", &format!("{P}/instances/db"), &[], &Value::Null)
            .await
            .status,
        400
    );
    call(
        &s,
        "PATCH",
        "instances/db",
        json!({"settings": {"deletionProtectionEnabled": false}}),
    )
    .await;
    call(&s, "DELETE", "instances/db", Value::Null).await;
    assert_eq!(
        s.json("GET", &format!("{P}/instances/db"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
