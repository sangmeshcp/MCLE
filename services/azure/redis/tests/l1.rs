#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/redis: Redis_Create, Redis_Get, Redis_Update, Redis_ListBySubscription, Redis_ListByResourceGroup, Redis_ListKeys, Redis_Delete, FirewallRules_CreateOrUpdate, FirewallRules_Get, FirewallRules_List, FirewallRules_Delete, PatchSchedules_CreateOrUpdate, PatchSchedules_Get, PatchSchedules_ListByRedisResource, PatchSchedules_Delete

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2024-11-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn caches_rules_and_schedules() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_redis::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let c = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Cache/redis/cache1");
    let r = call(&s, "PUT", &c, json!({"location": "eastus", "properties": {"sku": {"name": "Basic", "family": "C", "capacity": 0}}})).await;
    assert_eq!(r.status, 201);
    assert_eq!(
        r.json()["properties"]["hostName"],
        "cache1.redis.cache.windows.net"
    );
    assert_eq!(r.json()["properties"]["sslPort"], 6380);
    let r = call(
        &s,
        "PATCH",
        &c,
        json!({"properties": {"enableNonSslPort": true}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["enableNonSslPort"], true);
    assert_eq!(
        call(&s, "GET", &c, Value::Null).await.json()["properties"]["sku"]["name"],
        "Basic"
    );
    for list in [
        format!("{SUB}/providers/Microsoft.Cache/redis"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Cache/redis"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, Value::Null).await.json()["value"][0]["name"],
            "cache1"
        );
    }
    let keys = call(&s, "POST", &format!("{c}/listKeys"), Value::Null)
        .await
        .json();
    assert_eq!(keys["primaryKey"].as_str().unwrap().len(), 44);

    let fw = format!("{c}/firewallRules/office");
    let r = call(
        &s,
        "PUT",
        &fw,
        json!({"properties": {"startIP": "10.0.0.1", "endIP": "10.0.0.9"}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        call(&s, "GET", &fw, Value::Null).await.json()["properties"]["endIP"],
        "10.0.0.9"
    );
    assert_eq!(
        call(&s, "GET", &format!("{c}/firewallRules"), Value::Null)
            .await
            .json()["value"][0]["name"],
        "office"
    );
    assert_eq!(call(&s, "DELETE", &fw, Value::Null).await.status, 200);

    let ps = format!("{c}/patchSchedules/default");
    let body =
        json!({"properties": {"scheduleEntries": [{"dayOfWeek": "Monday", "startHourUtc": 2}]}});
    assert_eq!(call(&s, "PUT", &ps, body).await.status, 200);
    assert_eq!(
        call(&s, "GET", &ps, Value::Null).await.json()["properties"]["scheduleEntries"][0]
            ["dayOfWeek"],
        "Monday"
    );
    assert_eq!(
        call(&s, "GET", &format!("{c}/patchSchedules"), Value::Null)
            .await
            .json()["value"][0]["name"],
        "default"
    );
    assert_eq!(call(&s, "DELETE", &ps, Value::Null).await.status, 200);

    assert_eq!(call(&s, "DELETE", &c, Value::Null).await.status, 200);
    assert_eq!(
        call(&s, "POST", &format!("{c}/listKeys"), Value::Null)
            .await
            .status,
        404
    );
}
