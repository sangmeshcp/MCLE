#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.instanceConfigs.get, projects.instanceConfigs.list, projects.instances.create, projects.instances.get, projects.instances.list, projects.instances.patch, projects.instances.delete, projects.instances.getIamPolicy, projects.instances.setIamPolicy, projects.instances.testIamPermissions
// verifies(L1): projects.instances.databases.create, projects.instances.databases.get, projects.instances.databases.list, projects.instances.databases.getDdl, projects.instances.databases.updateDdl, projects.instances.databases.dropDatabase, projects.instances.databases.getIamPolicy, projects.instances.databases.setIamPolicy, projects.instances.databases.testIamPermissions
// verifies(L1): projects.instances.operations.get, projects.instances.databases.operations.get
// verifies(L1): projects.instances.databases.sessions.create, projects.instances.databases.sessions.batchCreate, projects.instances.databases.sessions.list, projects.instances.databases.sessions.get, projects.instances.databases.sessions.delete, projects.instances.databases.sessions.executeSql, projects.instances.databases.sessions.executeStreamingSql, projects.instances.databases.sessions.executeBatchDml
// verifies(L1): projects.instances.databases.sessions.read, projects.instances.databases.sessions.streamingRead, projects.instances.databases.sessions.beginTransaction, projects.instances.databases.sessions.commit, projects.instances.databases.sessions.rollback, projects.instances.databases.sessions.partitionQuery, projects.instances.databases.sessions.partitionRead, projects.instances.databases.sessions.batchWrite, projects.instances.databases.sessions.beginReadWrite, projects.instances.databases.sessions.beginPartitionedDml

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_spanner::facade(host, &*a)], vec![a])
    })
    .await
}

const P: &str = "/v1/projects/p";

fn instance(id: &str) -> Value {
    json!({"instanceId": id, "instance": {
        "config": "projects/p/instanceConfigs/emulator-config", "nodeCount": 1}})
}

#[tokio::test]
async fn instances_and_databases() {
    let s = server().await;
    let client = [("x-goog-api-client", "test")];
    let send = |method: &'static str, path: String, body: Value| {
        let s = &s;
        async move { s.json(method, &path, &client, &body).await }
    };
    let configs = send("GET", format!("{P}/instanceConfigs"), Value::Null).await;
    assert_eq!(configs.status, 200, "{}", configs.text());
    let r = send(
        "GET",
        format!("{P}/instanceConfigs/emulator-config"),
        Value::Null,
    )
    .await;
    assert_eq!(r.status, 200);

    let r = send("POST", format!("{P}/instances"), instance("one")).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let op = r.json();
    assert_eq!(op["done"], true);
    let name = op["name"].as_str().unwrap().to_string();
    let r = send("GET", format!("/v1/{name}"), Value::Null).await;
    assert_eq!(r.json()["name"], op["name"], "{}", r.text());
    let r = send("POST", format!("{P}/instances"), instance("one")).await;
    assert_eq!(r.status, 409);
    for bad in ["A", "a/..", "-a"] {
        let r = send("POST", format!("{P}/instances"), instance(bad)).await;
        assert_eq!(r.status, 400, "{bad}");
    }

    let i = format!("{P}/instances/one");
    let patch = json!({"instance": {"displayName": "newer"}, "fieldMask": "displayName"});
    let r = send("PATCH", i.clone(), patch).await;
    assert_eq!(r.json()["response"]["displayName"], "newer", "{}", r.text());
    let r = send("GET", format!("{P}/instances"), Value::Null).await;
    assert_eq!(r.json()["instances"][0]["displayName"], "newer");

    let d = format!("{i}/databases");
    let create = json!({"createStatement": "CREATE DATABASE `db`",
                        "extraStatements": ["CREATE TABLE T (K INT64) PRIMARY KEY (K)"]});
    let r = send("POST", d.clone(), create.clone()).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let name = r.json()["name"].as_str().unwrap().to_string();
    let r = send("GET", format!("/v1/{name}"), Value::Null).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(send("POST", d.clone(), create).await.status, 409);
    let r = send(
        "PATCH",
        format!("{d}/db/ddl"),
        json!({"statements": ["CREATE INDEX X ON T (K)"]}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = send("GET", format!("{d}/db/ddl"), Value::Null).await;
    assert_eq!(r.json()["statements"].as_array().unwrap().len(), 2);
    let r = send("GET", d.clone(), Value::Null).await;
    assert_eq!(r.json()["databases"].as_array().unwrap().len(), 1);

    for resource in [i.clone(), format!("{d}/db")] {
        let policy = json!({"policy": {"bindings": [
            {"role": "roles/spanner.databaseReader", "members": ["user:a@example.com"]}]}});
        let r = send("POST", format!("{resource}:setIamPolicy"), policy).await;
        assert_eq!(r.status, 200, "{}", r.text());
        let r = send("POST", format!("{resource}:getIamPolicy"), json!({})).await;
        assert_eq!(
            r.json()["bindings"][0]["role"],
            "roles/spanner.databaseReader"
        );
        let ask = json!({"permissions": ["spanner.databases.select"]});
        let r = send("POST", format!("{resource}:testIamPermissions"), ask).await;
        assert_eq!(r.status, 200, "{}", r.text());
    }

    // Data is the engine's: without one the answer says how to get it.
    let sessions = format!("{d}/db/sessions");
    let one = format!("{sessions}/s");
    let mut calls = vec![
        ("POST", sessions.clone()),
        ("POST", format!("{sessions}:batchCreate")),
        ("GET", sessions.clone()),
        ("GET", one.clone()),
        ("DELETE", one.clone()),
    ];
    for verb in [
        "executeSql",
        "executeStreamingSql",
        "executeBatchDml",
        "read",
        "streamingRead",
        "beginTransaction",
        "commit",
        "rollback",
        "partitionQuery",
        "partitionRead",
        "batchWrite",
    ] {
        calls.push(("POST", format!("{one}:{verb}")));
    }
    for (method, path) in calls {
        let body = match method {
            "POST" => json!({}),
            _ => Value::Null,
        };
        let r = send(method, path.clone(), body).await;
        assert_eq!(r.status, 501, "{method} {path}: {}", r.text());
        assert!(r.text().contains("--sidecars"), "{}", r.text());
    }

    assert_eq!(
        send("DELETE", format!("{d}/db"), Value::Null).await.status,
        200
    );
    assert_eq!(send("DELETE", i.clone(), Value::Null).await.status, 200);
    assert_eq!(send("GET", i, Value::Null).await.status, 404);
}

#[tokio::test]
async fn deeply_nested_input_is_refused() {
    let s = server().await;
    let mut body = String::from("{\"sql\":");
    body.push_str(&"[".repeat(30_000));
    body.push_str(&"]".repeat(30_000));
    body.push('}');
    let r = s
        .request(
            "POST",
            &format!("{P}/instances/i/databases/db/sessions/s:executeSql"),
            &[("content-type", "application/json")],
            body,
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
}
