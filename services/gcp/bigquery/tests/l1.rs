#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): datasets.insert, datasets.get, datasets.list, datasets.patch, datasets.update, datasets.delete, tables.insert, tables.get, tables.list, tables.patch, tables.update, tables.delete
// verifies(L1): tables.getIamPolicy, tables.setIamPolicy, tables.testIamPermissions

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_bigquery::facade(host, &*a)], vec![a])
    })
    .await
}

const DS: &str = "/bigquery/v2/projects/p/datasets";

#[tokio::test]
async fn datasets_and_tables() {
    let s = server().await;
    let r = s
        .json("POST", DS, &[], &json!({"datasetReference": {"datasetId": "d1", "projectId": "p"}, "labels": {"a": "b"}}))
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(r.json()["id"], "p:d1");
    assert_eq!(r.json()["location"], "US");
    let d = format!("{DS}/d1");
    assert_eq!(
        s.json("PATCH", &d, &[], &json!({"description": "x"}))
            .await
            .json()["labels"]["a"],
        "b"
    );
    let r = s
        .json("PUT", &d, &[], &json!({"friendlyName": "f"}))
        .await
        .json();
    assert!(r.get("labels").is_none());
    assert_eq!(r["friendlyName"], "f");
    assert_eq!(
        s.json("GET", DS, &[], &Value::Null).await.json()["datasets"][0]["id"],
        "p:d1"
    );

    let t = format!("{d}/tables");
    let schema = json!({"fields": [{"name": "id", "type": "STRING", "mode": "REQUIRED"}]});
    let r = s
        .json("POST", &t, &[], &json!({"tableReference": {"projectId": "p", "datasetId": "d1", "tableId": "t1"}, "schema": schema}))
        .await;
    assert_eq!(r.json()["type"], "TABLE");
    assert_eq!(r.json()["numRows"], "0");
    let one = format!("{t}/t1");
    assert_eq!(
        s.json("PATCH", &one, &[], &json!({"description": "y"}))
            .await
            .json()["schema"],
        schema
    );
    assert_eq!(
        s.json("PUT", &one, &[], &json!({"schema": schema}))
            .await
            .json()
            .get("description"),
        None
    );
    assert_eq!(
        s.json("GET", &one, &[], &Value::Null).await.json()["id"],
        "p:d1.t1"
    );
    assert_eq!(
        s.json("GET", &t, &[], &Value::Null).await.json()["totalItems"],
        1
    );
    assert_eq!(s.json("DELETE", &d, &[], &Value::Null).await.status, 400);
    assert_eq!(s.json("DELETE", &one, &[], &Value::Null).await.status, 204);
    assert_eq!(s.json("GET", &one, &[], &Value::Null).await.status, 404);
    assert_eq!(s.json("DELETE", &d, &[], &Value::Null).await.status, 204);
    assert_eq!(s.json("GET", &d, &[], &Value::Null).await.status, 404);
}

#[tokio::test]
async fn table_policies_and_queries_without_an_engine() {
    let s = server().await;
    s.json(
        "POST",
        DS,
        &[],
        &json!({"datasetReference": {"datasetId": "d1"}}),
    )
    .await;
    let t = format!("{DS}/d1/tables");
    s.json(
        "POST",
        &t,
        &[],
        &json!({"tableReference": {"tableId": "t"}}),
    )
    .await;
    let policy = json!({"policy": {"bindings": [
        {"role": "roles/bigquery.dataViewer", "members": ["user:a@example.com"]}]}});
    let r = s
        .json("POST", &format!("{t}/t:setIamPolicy"), &[], &policy)
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = s
        .json("POST", &format!("{t}/t:getIamPolicy"), &[], &json!({}))
        .await;
    assert_eq!(r.json()["bindings"][0]["role"], "roles/bigquery.dataViewer");
    let ask = json!({"permissions": ["bigquery.tables.getData"]});
    let r = s
        .json("POST", &format!("{t}/t:testIamPermissions"), &[], &ask)
        .await;
    assert_eq!(r.status, 200, "{}", r.text());

    let queries = DS.replace("datasets", "queries");
    let r = s
        .json("POST", &queries, &[], &json!({"query": "SELECT 1"}))
        .await;
    assert_eq!(r.status, 501);
    assert!(r.text().contains("--sidecars"), "{}", r.text());

    let mut body = String::from("{\"query\":");
    body.push_str(&"[".repeat(30_000));
    body.push_str(&"]".repeat(30_000));
    body.push('}');
    let r = s
        .request(
            "POST",
            &queries,
            &[("content-type", "application/json")],
            body,
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
}
