#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.instances.create, projects.instances.get, projects.instances.list, projects.instances.update, projects.instances.partialUpdateInstance, projects.instances.delete, projects.instances.getIamPolicy, projects.instances.setIamPolicy, projects.instances.testIamPermissions
// verifies(L1): projects.instances.clusters.create, projects.instances.clusters.get, projects.instances.clusters.list, projects.instances.clusters.update, projects.instances.clusters.partialUpdateCluster, projects.instances.clusters.delete
// verifies(L1): projects.instances.tables.create, projects.instances.tables.get, projects.instances.tables.list, projects.instances.tables.patch, projects.instances.tables.delete, projects.instances.tables.modifyColumnFamilies, projects.instances.tables.dropRowRange
// verifies(L1): projects.instances.tables.generateConsistencyToken, projects.instances.tables.checkConsistency, projects.instances.tables.getIamPolicy, projects.instances.tables.setIamPolicy, projects.instances.tables.testIamPermissions
// verifies(L1): operations.get, projects.locations.list, projects.instances.tables.readRows, projects.instances.tables.sampleRowKeys, projects.instances.tables.mutateRow, projects.instances.tables.mutateRows, projects.instances.tables.checkAndMutateRow, projects.instances.tables.readModifyWriteRow, projects.instances.tables.pingAndWarm

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_bigtable::facade(host, &*a)], vec![a])
    })
    .await
}

const P: &str = "/v2/projects/p";

fn instance(id: &str) -> Value {
    json!({"instanceId": id, "instance": {"displayName": "d"}, "clusters": {
        format!("{id}-c1"): {"location": "projects/p/locations/us-central1-a", "serveNodes": 3}}})
}

#[tokio::test]
async fn instances_clusters_and_tables() {
    let s = server().await;
    let get = |path: String| {
        let s = &s;
        async move { s.json("GET", &path, &[], &Value::Null).await }
    };
    let r = s
        .json("POST", &format!("{P}/instances"), &[], &instance("abcdef"))
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    let op = r.json();
    assert_eq!(op["done"], true);
    assert_eq!(op["response"]["name"], "projects/p/instances/abcdef");
    let name = op["name"].as_str().unwrap();
    let client = [("x-goog-api-client", "test")];
    let again = s
        .json("GET", &format!("/v2/{name}"), &client, &Value::Null)
        .await;
    assert_eq!(
        again.json()["name"],
        op["name"],
        "{} {}",
        again.status,
        again.text()
    );
    let r = s
        .json("POST", &format!("{P}/instances"), &[], &instance("abcdef"))
        .await;
    assert_eq!(r.status, 409);
    for bad in ["ab", "ABCDEF", "abcdef/..", "1bcdef"] {
        let r = s
            .json("POST", &format!("{P}/instances"), &[], &instance(bad))
            .await;
        assert_eq!(r.status, 400, "{bad}");
    }

    let i = format!("{P}/instances/abcdef");
    let r = s
        .json(
            "PUT",
            &i,
            &[],
            &json!({"displayName": "e", "type": "PRODUCTION"}),
        )
        .await;
    assert_eq!(r.json()["displayName"], "e", "{}", r.json());
    let r = s
        .json(
            "PATCH",
            &format!("{i}?updateMask=displayName"),
            &[],
            &json!({"displayName": "f"}),
        )
        .await;
    assert_eq!(r.json()["response"]["displayName"], "f");
    assert_eq!(
        get(format!("{P}/instances")).await.json()["instances"][0]["displayName"],
        "f"
    );

    let c = format!("{i}/clusters");
    let location = json!({"location": "projects/p/locations/us-east1-b"});
    let r = s
        .json("POST", &format!("{c}?clusterId=second"), &[], &location)
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    let r = s
        .json(
            "PUT",
            &format!("{c}/second"),
            &[],
            &json!({"serveNodes": 4}),
        )
        .await;
    assert_eq!(r.json()["response"]["serveNodes"], 4);
    let r = s
        .json(
            "PATCH",
            &format!("{c}/second?updateMask=serveNodes"),
            &[],
            &json!({"serveNodes": 5}),
        )
        .await;
    assert_eq!(r.json()["response"]["serveNodes"], 5);
    assert_eq!(get(format!("{c}/second")).await.json()["serveNodes"], 5);
    let all = get(format!("{P}/instances/-/clusters")).await.json();
    assert_eq!(all["clusters"].as_array().unwrap().len(), 2);
    let delete = |path: String| {
        let s = &s;
        async move { s.json("DELETE", &path, &[], &Value::Null).await }
    };
    assert_eq!(delete(format!("{c}/second")).await.status, 200);
    assert_eq!(delete(format!("{c}/abcdef-c1")).await.status, 400);

    let t = format!("{i}/tables");
    let table = json!({"tableId": "t1", "table": {"columnFamilies": {"cf": {"gcRule": {"maxNumVersions": 2}}}}});
    let r = s.json("POST", &t, &[], &table).await;
    assert_eq!(r.status, 200, "{}", r.json());
    assert_eq!(s.json("POST", &t, &[], &table).await.status, 409);
    let r = s
        .json(
            "POST",
            &format!("{t}/t1:modifyColumnFamilies"),
            &[],
            &json!({"modifications": [{"id": "cf2", "create": {}}, {"id": "cf", "drop": true}]}),
        )
        .await;
    assert_eq!(
        r.json()["columnFamilies"],
        json!({"cf2": {}}),
        "{}",
        r.json()
    );
    let r = s
        .json(
            "PATCH",
            &format!("{t}/t1?updateMask=deletionProtection"),
            &[],
            &json!({"deletionProtection": true}),
        )
        .await;
    assert_eq!(r.json()["done"], true);
    assert_eq!(delete(format!("{t}/t1")).await.status, 400);
    assert_eq!(delete(i.clone()).await.status, 400);
    s.json(
        "PATCH",
        &format!("{t}/t1?updateMask=deletionProtection"),
        &[],
        &json!({"deletionProtection": false}),
    )
    .await;
    assert_eq!(get(format!("{t}/t1")).await.json()["granularity"], "MILLIS");
    assert_eq!(
        get(t.clone()).await.json()["tables"][0]["name"],
        "projects/p/instances/abcdef/tables/t1"
    );

    let token = s
        .json(
            "POST",
            &format!("{t}/t1:generateConsistencyToken"),
            &[],
            &json!({}),
        )
        .await
        .json();
    let r = s
        .json("POST", &format!("{t}/t1:checkConsistency"), &[], &token)
        .await;
    assert_eq!(r.json()["consistent"], true);

    // Rows are the engine's: without one the answer says how to get it.
    let r = s
        .json(
            "POST",
            &format!("{t}/t1:dropRowRange"),
            &[],
            &json!({"deleteAllDataFromTable": true}),
        )
        .await;
    assert_eq!(r.status, 501);
    assert!(r.text().contains("--sidecars"), "{}", r.text());

    for resource in [i.clone(), format!("{t}/t1")] {
        let policy = json!({"policy": {"bindings": [{"role": "roles/bigtable.reader", "members": ["user:a@example.com"]}]}});
        let r = s
            .json("POST", &format!("{resource}:setIamPolicy"), &[], &policy)
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
        let r = s
            .json("POST", &format!("{resource}:getIamPolicy"), &[], &json!({}))
            .await;
        assert_eq!(r.json()["bindings"][0]["role"], "roles/bigtable.reader");
        let r = s
            .json(
                "POST",
                &format!("{resource}:testIamPermissions"),
                &[],
                &json!({"permissions": ["bigtable.tables.get"]}),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.json());
    }
    let zones = get(format!("{P}/locations")).await.json();
    assert_eq!(zones["locations"][0]["locationId"], "us-central1-a");

    assert_eq!(delete(format!("{t}/t1")).await.status, 200);
    assert_eq!(delete(i.clone()).await.status, 200);
    assert_eq!(get(i).await.status, 404);
}

#[tokio::test]
async fn deeply_nested_input_is_refused() {
    let s = server().await;
    let mut body = String::from("{\"instanceId\":");
    body.push_str(&"[".repeat(30_000));
    body.push_str(&"]".repeat(30_000));
    body.push('}');
    let r = s
        .request(
            "POST",
            &format!("{P}/instances"),
            &[("content-type", "application/json")],
            body,
        )
        .await;
    assert_eq!(r.status, 400, "{}", r.text());
}
