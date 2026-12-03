#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/eventhub: Namespaces_CreateOrUpdate, Namespaces_Get, Namespaces_Update, Namespaces_List, Namespaces_ListByResourceGroup, Namespaces_Delete, Namespaces_GetNetworkRuleSet, Namespaces_CreateOrUpdateNetworkRuleSet, Namespaces_ListNetworkRuleSet, Namespaces_GetAuthorizationRule, Namespaces_CreateOrUpdateAuthorizationRule, Namespaces_DeleteAuthorizationRule, Namespaces_ListAuthorizationRules, Namespaces_ListKeys
// verifies(L1): azure/eventhub: EventHubs_CreateOrUpdate, EventHubs_Get, EventHubs_Delete, EventHubs_ListByNamespace, EventHubs_GetAuthorizationRule, EventHubs_CreateOrUpdateAuthorizationRule, EventHubs_DeleteAuthorizationRule, EventHubs_ListAuthorizationRules, EventHubs_ListKeys, ConsumerGroups_CreateOrUpdate, ConsumerGroups_Get, ConsumerGroups_Delete, ConsumerGroups_ListByEventHub

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2024-01-01";

fn names(r: &TestResponse) -> Vec<String> {
    let mut n: Vec<String> = r.json()["value"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap().to_string())
        .collect();
    n.sort();
    n
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

async fn rules(s: &TestServer, parent: &str) -> String {
    let rule = format!("{parent}/authorizationRules/app");
    let r = call(
        s,
        "PUT",
        &rule,
        json!({"properties": {"rights": ["Listen"]}}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        call(s, "GET", &rule, Value::Null).await.json()["properties"]["rights"],
        json!(["Listen"])
    );
    assert!(names(
        &call(
            s,
            "GET",
            &format!("{parent}/authorizationRules"),
            Value::Null
        )
        .await
    )
    .contains(&"app".into()));
    let conn = call(s, "POST", &format!("{rule}/listKeys"), Value::Null)
        .await
        .json()["primaryConnectionString"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(call(s, "DELETE", &rule, Value::Null).await.status, 200);
    conn
}

#[tokio::test]
async fn namespaces_hubs_and_consumer_groups() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_eventhub::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let ns = format!("{SUB}/resourceGroups/rg/providers/Microsoft.EventHub/namespaces/ehns");

    let r = call(&s, "PUT", &ns, json!({"location": "eastus", "sku": {"name": "Standard", "tier": "Standard", "capacity": 1}})).await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["properties"]["status"], "Active");
    assert_eq!(r.json()["properties"]["maximumThroughputUnits"], 0);
    assert_eq!(
        call(&s, "PATCH", &ns, json!({"tags": {"k": "v"}}))
            .await
            .json()["tags"],
        json!({"k": "v"})
    );
    assert_eq!(call(&s, "GET", &ns, Value::Null).await.status, 200);
    for list in [
        format!("{SUB}/providers/Microsoft.EventHub/namespaces"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.EventHub/namespaces"),
    ] {
        assert_eq!(names(&call(&s, "GET", &list, Value::Null).await), ["ehns"]);
    }
    let nrs = format!("{ns}/networkRuleSets/default");
    assert_eq!(
        call(&s, "GET", &nrs, Value::Null).await.json()["properties"]["defaultAction"],
        "Allow"
    );
    assert_eq!(
        call(
            &s,
            "PUT",
            &nrs,
            json!({"properties": {"defaultAction": "Deny"}})
        )
        .await
        .json()["properties"]["defaultAction"],
        "Deny"
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{ns}/networkRuleSets"), Value::Null).await),
        ["default"]
    );
    let root = call(
        &s,
        "POST",
        &format!("{ns}/authorizationRules/RootManageSharedAccessKey/listKeys"),
        Value::Null,
    )
    .await;
    assert_eq!(root.json()["keyName"], "RootManageSharedAccessKey");
    rules(&s, &ns).await;

    let eh = format!("{ns}/eventhubs/orders");
    let r = call(&s, "PUT", &eh, json!({"properties": {"partitionCount": 2}})).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["partitionIds"], json!(["0", "1"]));
    assert_eq!(
        call(&s, "GET", &eh, Value::Null).await.json()["properties"]["status"],
        "Active"
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{ns}/eventhubs"), Value::Null).await),
        ["orders"]
    );
    assert!(rules(&s, &eh).await.ends_with(";EntityPath=orders"));

    let cg = format!("{eh}/consumergroups/app");
    assert_eq!(
        call(&s, "PUT", &cg, json!({"properties": {"userMetadata": "m"}}))
            .await
            .status,
        200
    );
    assert_eq!(
        call(&s, "GET", &cg, Value::Null).await.json()["properties"]["userMetadata"],
        "m"
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{eh}/consumergroups"), Value::Null).await),
        ["$Default", "app"]
    );
    assert_eq!(call(&s, "DELETE", &cg, Value::Null).await.status, 200);
    assert_eq!(call(&s, "DELETE", &eh, Value::Null).await.status, 200);

    assert_eq!(call(&s, "DELETE", &ns, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &nrs, Value::Null).await.status, 404);
}
