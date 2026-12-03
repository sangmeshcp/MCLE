#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.services.create, projects.locations.services.get, projects.locations.services.list, projects.locations.services.patch, projects.locations.services.delete, projects.locations.services.getIamPolicy, projects.locations.services.setIamPolicy, projects.locations.services.testIamPermissions

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_run::facade(host, &*a)], vec![a])
    })
    .await
}

const SVCS: &str = "/v2/projects/p/locations/us-central1/services";

#[tokio::test]
async fn services() {
    let s = server().await;
    let body = json!({"template": {"containers": [{"image": "us-docker.pkg.dev/cloudrun/container/hello"}]}});
    let r = s
        .json("POST", &format!("{SVCS}?serviceId=api"), &[], &body)
        .await;
    assert_eq!(r.json()["done"], true, "{}", r.json());
    assert_eq!(
        r.json()["response"]["name"],
        "projects/p/locations/us-central1/services/api"
    );
    let svc = s
        .json("GET", &format!("{SVCS}/api"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(svc["terminalCondition"]["state"], "CONDITION_SUCCEEDED");
    assert_eq!(svc["ingress"], "INGRESS_TRAFFIC_ALL");
    let r = s
        .json(
            "PATCH",
            &format!("{SVCS}/api"),
            &[],
            &json!({"description": "d"}),
        )
        .await;
    assert_eq!(r.json()["response"]["description"], "d");
    assert_eq!(
        s.json("GET", SVCS, &[], &Value::Null).await.json()["services"][0]["description"],
        "d"
    );

    let policy =
        json!({"policy": {"bindings": [{"role": "roles/run.invoker", "members": ["allUsers"]}]}});
    assert_eq!(
        s.json("POST", &format!("{SVCS}/api:setIamPolicy"), &[], &policy)
            .await
            .status,
        200
    );
    let p = s
        .json(
            "GET",
            &format!("{SVCS}/api:getIamPolicy"),
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(p["bindings"][0]["members"][0], "allUsers");
    let t = s
        .json(
            "POST",
            &format!("{SVCS}/api:testIamPermissions"),
            &[],
            &json!({"permissions": ["run.services.get"]}),
        )
        .await;
    assert_eq!(t.status, 200);
    assert_eq!(
        s.json(
            "GET",
            &format!("{SVCS}/nope:getIamPolicy"),
            &[],
            &Value::Null
        )
        .await
        .status,
        404
    );

    assert_eq!(
        s.json("DELETE", &format!("{SVCS}/api"), &[], &Value::Null)
            .await
            .json()["done"],
        true
    );
    assert_eq!(
        s.json("GET", &format!("{SVCS}/api"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
