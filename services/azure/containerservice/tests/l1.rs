#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/containerservice: ManagedClusters_CreateOrUpdate, ManagedClusters_Get, ManagedClusters_UpdateTags, ManagedClusters_List, ManagedClusters_ListByResourceGroup, ManagedClusters_Delete, ManagedClusters_ListClusterUserCredentials, ManagedClusters_ListClusterAdminCredentials, ManagedClusters_ListClusterMonitoringUserCredentials, ManagedClusters_Start, ManagedClusters_Stop, AgentPools_Get, AgentPools_CreateOrUpdate, AgentPools_List, AgentPools_Delete, MaintenanceConfigurations_CreateOrUpdate, MaintenanceConfigurations_Get, MaintenanceConfigurations_ListByManagedCluster, MaintenanceConfigurations_Delete

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2026-07-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn clusters_pools_and_credentials() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_containerservice::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let c =
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.ContainerService/managedClusters/k1");
    let r = call(&s, "PUT", &c, json!({"location": "eastus", "identity": {"type": "SystemAssigned"},
        "properties": {"dnsPrefix": "k1", "agentPoolProfiles": [{"name": "default", "count": 1, "vmSize": "Standard_D2s_v3"}]}})).await;
    assert_eq!(r.status, 201);
    let b = r.json();
    let p = &b["properties"];
    assert!(p["fqdn"]
        .as_str()
        .unwrap()
        .ends_with(".hcp.eastus.azmk8s.io"));
    assert_eq!(p["nodeResourceGroup"], "MC_rg_k1_eastus");
    assert_eq!(p["agentPoolProfiles"][0]["mode"], "System");
    let principal = b["identity"]["principalId"].clone();
    assert!(principal.is_string());

    let r = call(&s, "PATCH", &c, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    assert_eq!(r.json()["identity"]["principalId"], principal);
    for list in [
        format!("{SUB}/providers/Microsoft.ContainerService/managedClusters"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.ContainerService/managedClusters"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "k1"
        );
    }

    for (action, user) in [
        ("listClusterUserCredential", "clusterUser"),
        ("listClusterAdminCredential", "clusterAdmin"),
        (
            "listClusterMonitoringUserCredential",
            "clusterMonitoringUser",
        ),
    ] {
        let r = call(&s, "POST", &format!("{c}/{action}"), Value::Null).await;
        assert_eq!(r.json()["kubeconfigs"][0]["name"], user);
    }
    for (action, state) in [("stop", "Stopped"), ("start", "Running")] {
        assert_eq!(
            call(&s, "POST", &format!("{c}/{action}"), Value::Null)
                .await
                .status,
            204
        );
        assert_eq!(
            call(&s, "GET", &c, Value::Null).await.json()["properties"]["powerState"]["code"],
            state
        );
    }

    let np = format!("{c}/agentPools/user1");
    let r = call(
        &s,
        "PUT",
        &np,
        json!({"properties": {"count": 2, "vmSize": "Standard_D2s_v3"}}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["mode"], "User");
    assert_eq!(
        call(&s, "GET", &np, Value::Null).await.json()["properties"]["count"],
        2
    );
    let pools = call(&s, "GET", &format!("{c}/agentPools"), Value::Null)
        .await
        .json();
    assert_eq!(pools["value"].as_array().unwrap().len(), 2);
    assert_eq!(
        call(&s, "GET", &c, Value::Null).await.json()["properties"]["agentPoolProfiles"][1]["name"],
        "user1"
    );
    assert_eq!(call(&s, "DELETE", &np, Value::Null).await.status, 204);
    assert_eq!(call(&s, "GET", &np, Value::Null).await.status, 404);

    let mc = format!("{c}/maintenanceConfigurations/default");
    assert_eq!(call(&s, "GET", &mc, Value::Null).await.status, 404);
    let r = call(
        &s,
        "PUT",
        &mc,
        json!({"properties": {"timeInWeek": [{"day": "Monday", "hourSlots": [1]}]}}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(
        call(
            &s,
            "GET",
            &format!("{c}/maintenanceConfigurations"),
            Value::Null
        )
        .await
        .json()["value"][0]["name"],
        "default"
    );
    assert_eq!(call(&s, "DELETE", &mc, Value::Null).await.status, 200);

    assert_eq!(call(&s, "DELETE", &c, Value::Null).await.status, 204);
    assert_eq!(call(&s, "GET", &c, Value::Null).await.status, 404);
}
