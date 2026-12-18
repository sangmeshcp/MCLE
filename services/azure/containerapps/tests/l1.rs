#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): azure/containerapps: ManagedEnvironments_CreateOrUpdate, ManagedEnvironments_Get, ManagedEnvironments_Update, ManagedEnvironments_Delete, ManagedEnvironments_ListBySubscription, ManagedEnvironments_ListByResourceGroup, ContainerApps_CreateOrUpdate, ContainerApps_Get, ContainerApps_Update, ContainerApps_Delete, ContainerApps_ListBySubscription, ContainerApps_ListByResourceGroup, ContainerApps_ListSecrets, ContainerApps_Start, ContainerApps_Stop

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const SUB: &str = "/subscriptions/00000000-0000-0000-0000-000000000000";
const V: &str = "?api-version=2025-07-01";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(method, &format!("{path}{V}"), &[], &body).await
}

#[tokio::test]
async fn environments_apps_and_secrets() {
    let s = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_containerapps::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let rg = format!("{SUB}/resourceGroups/rg/providers/Microsoft.App");
    let env = format!("{rg}/managedEnvironments/env1");
    let r = call(&s, "PUT", &env, json!({"location": "eastus", "properties": {"appLogsConfiguration": {
        "destination": "log-analytics", "logAnalyticsConfiguration": {"customerId": "c", "sharedKey": "k"}}}})).await;
    assert!(r.status == 200 || r.status == 201);
    let p = r.json()["properties"].clone();
    let domain = p["defaultDomain"].as_str().unwrap().to_string();
    assert!(domain.ends_with(".eastus.azurecontainerapps.io"));
    assert!(p["appLogsConfiguration"]["logAnalyticsConfiguration"]
        .get("sharedKey")
        .is_none());
    let r = call(&s, "PATCH", &env, json!({"tags": {"a": "b"}})).await;
    assert_eq!(r.json()["properties"]["defaultDomain"], domain.as_str());

    let app = format!("{rg}/containerApps/app1");
    let r = call(&s, "PUT", &app, json!({"location": "eastus", "properties": {"managedEnvironmentId": env,
        "configuration": {"secrets": [{"name": "pw", "value": "hunter2"}], "ingress": {"external": true, "targetPort": 80}},
        "template": {"containers": [{"name": "c", "image": "nginx"}]}}})).await;
    let b = r.json();
    assert_eq!(b["location"], "eastus");
    assert_eq!(
        b["properties"]["configuration"]["ingress"]["fqdn"],
        format!("app1.{domain}")
    );
    assert!(b["properties"]["latestRevisionName"]
        .as_str()
        .unwrap()
        .starts_with("app1--"));
    assert!(b["properties"]["configuration"]["secrets"][0]
        .get("value")
        .is_none());
    let r = call(&s, "POST", &format!("{app}/listSecrets"), Value::Null).await;
    assert_eq!(r.json()["value"][0]["value"], "hunter2");
    let r = call(&s, "PATCH", &app, json!({"tags": {"x": "y"}})).await;
    assert_eq!(r.json()["tags"]["x"], "y");

    for (action, state) in [("stop", "Stopped"), ("start", "Running")] {
        call(&s, "POST", &format!("{app}/{action}"), Value::Null).await;
        assert_eq!(
            call(&s, "GET", &app, Value::Null).await.json()["properties"]["runningStatus"],
            state
        );
    }
    for (list, name) in [
        (
            format!("{SUB}/providers/Microsoft.App/containerApps"),
            "app1",
        ),
        (format!("{rg}/containerApps"), "app1"),
        (
            format!("{SUB}/providers/Microsoft.App/managedEnvironments"),
            "env1",
        ),
        (format!("{rg}/managedEnvironments"), "env1"),
    ] {
        let page = call(&s, "GET", &list, Value::Null).await.json();
        assert_eq!(page["value"][0]["name"], name);
        assert!(
            page["value"][0]["properties"]["configuration"]["secrets"][0]
                .get("value")
                .is_none()
        );
    }
    assert!(call(&s, "DELETE", &app, Value::Null).await.status < 300);
    assert_eq!(call(&s, "GET", &app, Value::Null).await.status, 404);
    assert!(call(&s, "DELETE", &env, Value::Null).await.status < 300);
    assert_eq!(call(&s, "GET", &env, Value::Null).await.status, 404);
}
