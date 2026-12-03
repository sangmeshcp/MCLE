#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/loadbalancer: LoadBalancers_CreateOrUpdate, LoadBalancers_Get, LoadBalancers_UpdateTags, LoadBalancers_List, LoadBalancers_ListAll, LoadBalancers_Delete, LoadBalancerBackendAddressPools_CreateOrUpdate, LoadBalancerBackendAddressPools_Get, LoadBalancerBackendAddressPools_List, LoadBalancerBackendAddressPools_Delete, InboundNatRules_CreateOrUpdate, InboundNatRules_Get, InboundNatRules_List, InboundNatRules_Delete, LoadBalancerFrontendIPConfigurations_Get, LoadBalancerFrontendIPConfigurations_List, LoadBalancerLoadBalancingRules_Get, LoadBalancerLoadBalancingRules_List, LoadBalancerOutboundRules_Get, LoadBalancerOutboundRules_List, LoadBalancerProbes_Get, LoadBalancerProbes_List

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2025-07-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn load_balancers_and_children() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_loadbalancer::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let lb = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/loadBalancers/lb1");
    let r = call(
        &s,
        "PUT",
        &lb,
        json!({"location": "eastus", "sku": {"name": "Standard"}}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(
        r.json()["properties"]["frontendIPConfigurations"],
        json!([])
    );

    let fe = json!({"name": "fe", "properties": {"publicIPAddress": {"id": "/x/pip"}}});
    let rule = json!({"name": "http", "properties": {"protocol": "Tcp", "frontendPort": 80, "backendPort": 80}});
    let probe = json!({"name": "hp", "properties": {"protocol": "Tcp", "port": 80}});
    let out = json!({"name": "out", "properties": {"protocol": "All"}});
    let r = call(&s, "PUT", &lb, json!({"location": "eastus", "sku": {"name": "Standard"}, "properties": {
        "frontendIPConfigurations": [fe], "loadBalancingRules": [rule], "probes": [probe], "outboundRules": [out]}})).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json()["properties"]["frontendIPConfigurations"][0]["id"],
        format!("{lb}/frontendIPConfigurations/fe")
    );

    for (seg, name) in [
        ("frontendIPConfigurations", "fe"),
        ("loadBalancingRules", "http"),
        ("probes", "hp"),
        ("outboundRules", "out"),
    ] {
        let list = call(&s, "GET", &format!("{lb}/{seg}"), Value::Null).await;
        assert_eq!(list.json()["value"][0]["name"], name);
        let one = call(&s, "GET", &format!("{lb}/{seg}/{name}"), Value::Null).await;
        assert_eq!(one.json()["properties"]["provisioningState"], "Succeeded");
    }

    for seg in ["backendAddressPools", "inboundNatRules"] {
        let item = format!("{lb}/{seg}/c1");
        let r = call(
            &s,
            "PUT",
            &item,
            json!({"properties": {"frontendPort": 22}}),
        )
        .await;
        assert_eq!(r.status, 201);
        assert_eq!(r.json()["id"], item);
        assert_eq!(
            call(&s, "GET", &item, Value::Null).await.json()["properties"]["frontendPort"],
            22
        );
        assert_eq!(
            call(&s, "GET", &format!("{lb}/{seg}"), Value::Null)
                .await
                .json()["value"][0]["name"],
            "c1"
        );
        assert_eq!(
            call(&s, "GET", &lb, Value::Null).await.json()["properties"][seg][0]["name"],
            "c1"
        );
        assert_eq!(call(&s, "DELETE", &item, Value::Null).await.status, 200);
        assert_eq!(call(&s, "GET", &item, Value::Null).await.status, 404);
    }

    let r = call(&s, "PATCH", &lb, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    for list in [
        format!("{SUB}/providers/Microsoft.Network/loadBalancers"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Network/loadBalancers"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "lb1"
        );
    }
    assert_eq!(call(&s, "DELETE", &lb, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &lb, Value::Null).await.status, 404);
}
