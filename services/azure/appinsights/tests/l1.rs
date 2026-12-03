#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/appinsights: Components_CreateOrUpdate, Components_Get, Components_UpdateTags, Components_List, Components_ListByResourceGroup, Components_Delete, ComponentCurrentBillingFeatures_Get, ComponentCurrentBillingFeatures_Update, ComponentQuotaStatus_Get

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";

async fn call(s: &TestServer, method: &str, path: &str, v: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}?api-version={v}"), &[], &body)
        .await
}

#[tokio::test]
async fn components_and_billing() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_appinsights::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let c = format!("{SUB}/resourceGroups/rg/providers/Microsoft.Insights/components/app1");
    let v = "2020-02-02";
    let r = call(
        &s,
        "PUT",
        &c,
        v,
        json!({"location": "eastus", "kind": "web", "properties": {"Application_Type": "web"}}),
    )
    .await;
    assert_eq!(r.status, 200);
    let ikey = r.json()["properties"]["InstrumentationKey"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(r.json()["properties"]["ConnectionString"]
        .as_str()
        .unwrap()
        .starts_with(&format!("InstrumentationKey={ikey};")));

    let r = call(&s, "PUT", &c, v, json!({"location": "eastus", "kind": "web", "properties": {"Application_Type": "web", "RetentionInDays": 30}})).await;
    assert_eq!(r.json()["properties"]["InstrumentationKey"], ikey.as_str());
    assert_eq!(r.json()["properties"]["RetentionInDays"], 30);

    let r = call(&s, "PATCH", &c, v, json!({"tags": {"env": "dev"}})).await;
    assert_eq!(r.json()["tags"]["env"], "dev");
    assert_eq!(
        call(&s, "GET", &c, v, Value::Null).await.json()["properties"]["AppId"],
        r.json()["properties"]["AppId"]
    );
    for list in [
        format!("{SUB}/providers/Microsoft.Insights/components"),
        format!("{SUB}/resourceGroups/rg/providers/Microsoft.Insights/components"),
    ] {
        assert_eq!(
            call(&s, "GET", &list, v, Value::Null).await.json()["value"][0]["name"],
            "app1"
        );
    }

    let b = format!("{c}/currentbillingfeatures");
    let bv = "2015-05-01";
    let r = call(&s, "GET", &b, bv, Value::Null).await;
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["CurrentBillingFeatures"][0], "Basic");
    let r = call(&s, "PUT", &b, bv, json!({"CurrentBillingFeatures": ["Basic"], "DataVolumeCap": {"Cap": 5.0, "StopSendNotificationWhenHitCap": true}})).await;
    assert_eq!(r.status, 200);
    assert_eq!(
        call(&s, "GET", &b, bv, Value::Null).await.json()["DataVolumeCap"]["Cap"],
        5.0
    );
    let q = call(&s, "GET", &format!("{c}/quotastatus"), bv, Value::Null).await;
    assert_eq!(q.json()["ShouldBeThrottled"], false);

    assert_eq!(call(&s, "DELETE", &c, v, Value::Null).await.status, 200);
    assert_eq!(call(&s, "GET", &c, v, Value::Null).await.status, 404);
    assert_eq!(call(&s, "GET", &b, bv, Value::Null).await.status, 404);
}
