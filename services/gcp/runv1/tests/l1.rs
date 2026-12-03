#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.services.getIamPolicy, projects.locations.services.setIamPolicy, projects.locations.services.testIamPermissions

use mcle_engine_crud::CrudEngine;
use mcle_sdk::crud::CrudTarget;
use mcle_sdk::SandboxId;
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const SVC: &str = "/v1/projects/p/locations/us-central1/services/api";

/// Cloud Run v1 serves IAM for the services the v2 API keeps.
#[tokio::test]
async fn service_iam_policy() {
    let s = TestServer::start(|host| {
        let t = CrudTarget {
            id: "projects/p/locations/us-central1/services/api".into(),
            name: "api".into(),
            parent: "projects/p/locations/us-central1".into(),
        };
        CrudEngine::new(host)
            .create(&SandboxId::default(), "service", &t, json!({}))
            .unwrap();
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_runv1::facade(host, &*a)], vec![a])
    })
    .await;
    let policy =
        json!({"policy": {"bindings": [{"role": "roles/run.invoker", "members": ["allUsers"]}]}});
    assert_eq!(
        s.json("POST", &format!("{SVC}:setIamPolicy"), &[], &policy)
            .await
            .status,
        200
    );
    let p = s
        .json("GET", &format!("{SVC}:getIamPolicy"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(p["bindings"][0]["role"], "roles/run.invoker");
    let t = s
        .json(
            "POST",
            &format!("{SVC}:testIamPermissions"),
            &[],
            &json!({"permissions": ["run.routes.invoke"]}),
        )
        .await;
    assert_eq!(t.status, 200);
    let missing = "/v1/projects/p/locations/us-central1/services/nope:getIamPolicy";
    assert_eq!(s.json("GET", missing, &[], &Value::Null).await.status, 404);
}
