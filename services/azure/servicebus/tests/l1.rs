#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/servicebus: Namespaces_CreateOrUpdate, Namespaces_Get, Namespaces_Update, Namespaces_List, Namespaces_ListByResourceGroup, Namespaces_Delete, Namespaces_GetNetworkRuleSet, Namespaces_CreateOrUpdateNetworkRuleSet, Namespaces_ListNetworkRuleSets, Namespaces_GetAuthorizationRule, Namespaces_CreateOrUpdateAuthorizationRule, Namespaces_DeleteAuthorizationRule, Namespaces_ListAuthorizationRules, Namespaces_ListKeys
// verifies(L1): azure/servicebus: Queues_CreateOrUpdate, Queues_Get, Queues_Delete, Queues_ListByNamespace, Queues_GetAuthorizationRule, Queues_CreateOrUpdateAuthorizationRule, Queues_DeleteAuthorizationRule, Queues_ListAuthorizationRules, Queues_ListKeys
// verifies(L1): azure/servicebus: Topics_CreateOrUpdate, Topics_Get, Topics_Delete, Topics_ListByNamespace, Topics_GetAuthorizationRule, Topics_CreateOrUpdateAuthorizationRule, Topics_DeleteAuthorizationRule, Topics_ListAuthorizationRules, Topics_ListKeys
// verifies(L1): azure/servicebus: Subscriptions_CreateOrUpdate, Subscriptions_Get, Subscriptions_Delete, Subscriptions_ListByTopic, Rules_CreateOrUpdate, Rules_Get, Rules_Delete, Rules_ListBySubscriptions

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2026-01-01";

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

/// Authorization rule CRUD and keys under `parent`; returns the primary connection string.
async fn rules(s: &TestServer, parent: &str, rules_seg: &str) -> String {
    let rule = format!("{parent}/{rules_seg}/app");
    let r = call(s, "PUT", &rule, json!({"properties": {"rights": ["Send"]}})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        call(s, "GET", &rule, Value::Null).await.json()["properties"]["rights"],
        json!(["Send"])
    );
    assert!(
        names(&call(s, "GET", &format!("{parent}/{rules_seg}"), Value::Null).await)
            .contains(&"app".into())
    );
    let keys = call(s, "POST", &format!("{rule}/listKeys"), Value::Null)
        .await
        .json();
    assert_eq!(keys["keyName"], "app");
    let conn = keys["primaryConnectionString"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(call(s, "DELETE", &rule, Value::Null).await.status, 200);
    assert_eq!(
        call(s, "POST", &format!("{rule}/listKeys"), Value::Null)
            .await
            .status,
        404
    );
    conn
}

#[tokio::test]
async fn namespaces_entities_and_keys() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_servicebus::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let ns = format!("{SUB}/resourceGroups/rg/providers/Microsoft.ServiceBus/namespaces/sbns");

    let r = call(
        &s,
        "PUT",
        &ns,
        json!({"location": "East US", "sku": {"name": "Standard", "tier": "Standard"}}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(r.json()["location"], "eastus");
    assert_eq!(
        r.json()["properties"]["serviceBusEndpoint"],
        "https://sbns.servicebus.windows.net:443/"
    );
    let r = call(&s, "PATCH", &ns, json!({"tags": {"k": "v"}})).await;
    assert_eq!(r.json()["tags"], json!({"k": "v"}));
    assert_eq!(
        call(&s, "GET", &ns, Value::Null).await.json()["sku"]["name"],
        "Standard"
    );
    for list in [
        format!("{SUB}/providers/Microsoft.ServiceBus/namespaces"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.ServiceBus/namespaces"),
    ] {
        assert_eq!(names(&call(&s, "GET", &list, Value::Null).await), ["sbns"]);
    }

    let nrs = format!("{ns}/networkRuleSets/default");
    assert_eq!(
        call(&s, "GET", &nrs, Value::Null).await.json()["properties"]["defaultAction"],
        "Allow"
    );
    let r = call(
        &s,
        "PUT",
        &nrs,
        json!({"properties": {"defaultAction": "Deny"}}),
    )
    .await;
    assert_eq!(r.json()["properties"]["defaultAction"], "Deny");
    assert_eq!(
        names(&call(&s, "GET", &format!("{ns}/networkRuleSets"), Value::Null).await),
        ["default"]
    );

    let root = call(
        &s,
        "POST",
        &format!("{ns}/AuthorizationRules/RootManageSharedAccessKey/listKeys"),
        Value::Null,
    )
    .await;
    assert!(root.json()["primaryConnectionString"]
        .as_str()
        .unwrap()
        .starts_with(
        "Endpoint=sb://sbns.servicebus.windows.net/;SharedAccessKeyName=RootManageSharedAccessKey;"
    ));
    rules(&s, &ns, "AuthorizationRules").await;

    let q = format!("{ns}/queues/q1");
    let r = call(
        &s,
        "PUT",
        &q,
        json!({"properties": {"maxDeliveryCount": 5}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["properties"]["maxDeliveryCount"], 5);
    assert_eq!(r.json()["properties"]["lockDuration"], "PT1M");
    assert_eq!(call(&s, "GET", &q, Value::Null).await.status, 200);
    assert_eq!(
        names(&call(&s, "GET", &format!("{ns}/queues"), Value::Null).await),
        ["q1"]
    );
    assert!(rules(&s, &q, "authorizationRules")
        .await
        .ends_with(";EntityPath=q1"));
    assert_eq!(call(&s, "DELETE", &q, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &q, Value::Null).await.status, 404);

    let t = format!("{ns}/topics/t1");
    assert_eq!(
        call(&s, "PUT", &t, json!({"properties": {}})).await.status,
        200
    );
    assert_eq!(
        call(&s, "GET", &t, Value::Null).await.json()["type"],
        "Microsoft.ServiceBus/Namespaces/Topics"
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{ns}/topics"), Value::Null).await),
        ["t1"]
    );
    assert!(rules(&s, &t, "authorizationRules")
        .await
        .ends_with(";EntityPath=t1"));

    let sub = format!("{t}/subscriptions/s1");
    let r = call(
        &s,
        "PUT",
        &sub,
        json!({"properties": {"isClientAffine": false, "clientAffineProperties": {}}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert!(r.json()["properties"]
        .get("clientAffineProperties")
        .is_none());
    assert_eq!(
        call(&s, "GET", &sub, Value::Null).await.json()["properties"]["maxDeliveryCount"],
        10
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{t}/subscriptions"), Value::Null).await),
        ["s1"]
    );

    let rule = format!("{sub}/rules/r1");
    let r = call(
        &s,
        "PUT",
        &rule,
        json!({"properties": {"filterType": "SqlFilter", "sqlFilter": {"sqlExpression": "1=1"}}}),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        call(&s, "GET", &rule, Value::Null).await.json()["properties"]["filterType"],
        "SqlFilter"
    );
    assert_eq!(
        names(&call(&s, "GET", &format!("{sub}/rules"), Value::Null).await),
        ["r1"]
    );
    assert_eq!(call(&s, "DELETE", &rule, Value::Null).await.status, 200);
    assert_eq!(call(&s, "DELETE", &sub, Value::Null).await.status, 200);

    assert_eq!(call(&s, "DELETE", &ns, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &t, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &nrs, Value::Null).await.status, 404);
}
