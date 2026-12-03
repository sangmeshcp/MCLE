#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.getServerConfig, projects.locations.operations.get, projects.locations.operations.list, projects.locations.clusters.create, projects.locations.clusters.get, projects.locations.clusters.list, projects.locations.clusters.update, projects.locations.clusters.delete, projects.locations.clusters.setResourceLabels, projects.locations.clusters.nodePools.create, projects.locations.clusters.nodePools.get, projects.locations.clusters.nodePools.list, projects.locations.clusters.nodePools.update, projects.locations.clusters.nodePools.delete, projects.locations.clusters.nodePools.setSize, projects.locations.clusters.nodePools.setManagement

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_container::facade(host, &*a)], vec![a])
    })
    .await
}

const L: &str = "/v1/projects/p/locations/us-central1-a";

async fn call(s: &TestServer, m: &str, path: &str, body: Value) -> Value {
    let r = s.json(m, &format!("{L}/{path}"), &[], &body).await;
    assert!(r.status < 300, "{m} {path}: {} {}", r.status, r.json());
    r.json()
}

#[tokio::test]
async fn clusters_and_node_pools() {
    let s = server().await;
    let op = call(&s, "POST", "clusters", json!({"cluster": {"name": "gke", "initialNodeCount": 1, "nodePools": [{"name": "default-pool", "initialNodeCount": 1}]}})).await;
    assert_eq!(op["status"], "DONE");
    let name = op["name"].as_str().unwrap();
    assert_eq!(
        call(&s, "GET", &format!("operations/{name}"), Value::Null).await["operationType"],
        "CREATE_CLUSTER"
    );
    assert!(
        !call(&s, "GET", "operations", Value::Null).await["operations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        s.json(
            "POST",
            &format!("{L}/clusters"),
            &[],
            &json!({"cluster": {"name": "gke"}})
        )
        .await
        .status,
        409
    );
    let c = call(&s, "GET", "clusters/gke", Value::Null).await;
    assert_eq!(c["status"], "RUNNING");
    assert_eq!(c["locations"], json!(["us-central1-a"]));
    assert_eq!(
        c["networkConfig"]["network"],
        "projects/p/global/networks/default"
    );
    assert_eq!(
        c["nodePools"][0]["instanceGroupUrls"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(&s, "GET", "clusters", Value::Null).await["clusters"][0]["name"],
        "gke"
    );
    assert_eq!(
        call(&s, "GET", "serverConfig", Value::Null).await["defaultImageType"],
        "COS_CONTAINERD"
    );

    call(
        &s,
        "POST",
        "clusters/gke:setResourceLabels",
        json!({"resourceLabels": {"env": "dev"}}),
    )
    .await;
    call(&s, "PUT", "clusters/gke", json!({"update": {"desiredLoggingService": "none", "desiredMasterVersion": "1.34.0-gke.1"}})).await;
    let c = call(&s, "GET", "clusters/gke", Value::Null).await;
    assert_eq!(c["resourceLabels"]["env"], "dev");
    assert_eq!(c["loggingService"], "none");
    assert_eq!(c["currentMasterVersion"], "1.34.0-gke.1");

    call(
        &s,
        "DELETE",
        "clusters/gke/nodePools/default-pool",
        Value::Null,
    )
    .await;
    call(&s, "POST", "clusters/gke/nodePools", json!({"nodePool": {"name": "np", "initialNodeCount": 2, "config": {"machineType": "e2-small"}}})).await;
    let np = call(&s, "GET", "clusters/gke/nodePools/np", Value::Null).await;
    assert_eq!(np["config"]["machineType"], "e2-small");
    assert_eq!(np["config"]["diskSizeGb"], 100);
    assert_eq!(np["instanceGroupUrls"].as_array().unwrap().len(), 1);
    assert_eq!(
        call(&s, "GET", "clusters/gke/nodePools", Value::Null).await["nodePools"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    call(
        &s,
        "POST",
        "clusters/gke/nodePools/np:setSize",
        json!({"nodeCount": 3}),
    )
    .await;
    call(
        &s,
        "POST",
        "clusters/gke/nodePools/np:setManagement",
        json!({"management": {"autoRepair": false, "autoUpgrade": true}}),
    )
    .await;
    call(
        &s,
        "PUT",
        "clusters/gke/nodePools/np",
        json!({"nodeVersion": "1.34.0-gke.1", "labels": {"a": "b"}}),
    )
    .await;
    let np = call(&s, "GET", "clusters/gke/nodePools/np", Value::Null).await;
    assert_eq!(np["management"]["autoRepair"], false);
    assert_eq!(np["version"], "1.34.0-gke.1");
    assert_eq!(np["config"]["labels"]["a"], "b");
    call(&s, "DELETE", "clusters/gke", Value::Null).await;
    assert_eq!(
        s.json("GET", &format!("{L}/clusters/gke"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
