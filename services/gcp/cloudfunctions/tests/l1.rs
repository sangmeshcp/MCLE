#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.functions.create, projects.locations.functions.get, projects.locations.functions.list, projects.locations.functions.patch, projects.locations.functions.delete, projects.locations.functions.getIamPolicy, projects.locations.functions.setIamPolicy, projects.locations.functions.testIamPermissions

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (
            vec![mcle_svc_gcp_cloudfunctions::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

const FNS: &str = "/v2/projects/p/locations/us-central1/functions";

#[tokio::test]
async fn functions() {
    let s = server().await;
    let body = json!({"buildConfig": {"runtime": "python312", "entryPoint": "main"}, "serviceConfig": {"availableMemory": "256M"}});
    let r = s
        .json("POST", &format!("{FNS}?functionId=hello"), &[], &body)
        .await;
    assert_eq!(r.json()["done"], true, "{}", r.json());
    assert_eq!(
        r.json()["response"]["name"],
        "projects/p/locations/us-central1/functions/hello"
    );
    let f = s
        .json("GET", &format!("{FNS}/hello"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(f["state"], "ACTIVE");
    assert_eq!(f["environment"], "GEN_2");
    let r = s
        .json(
            "PATCH",
            &format!("{FNS}/hello?updateMask=description"),
            &[],
            &json!({"description": "d"}),
        )
        .await;
    assert_eq!(r.json()["response"]["description"], "d");
    assert_eq!(
        s.json("GET", FNS, &[], &Value::Null).await.json()["functions"][0]["description"],
        "d"
    );

    let policy = json!({"policy": {"bindings": [{"role": "roles/cloudfunctions.invoker", "members": ["allUsers"]}]}});
    assert_eq!(
        s.json("POST", &format!("{FNS}/hello:setIamPolicy"), &[], &policy)
            .await
            .status,
        200
    );
    let p = s
        .json(
            "GET",
            &format!("{FNS}/hello:getIamPolicy"),
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(p["bindings"][0]["role"], "roles/cloudfunctions.invoker");
    let t = s
        .json(
            "POST",
            &format!("{FNS}/hello:testIamPermissions"),
            &[],
            &json!({"permissions": ["cloudfunctions.functions.invoke"]}),
        )
        .await;
    assert_eq!(t.status, 200);

    assert_eq!(
        s.json("DELETE", &format!("{FNS}/hello"), &[], &Value::Null)
            .await
            .json()["done"],
        true
    );
    assert_eq!(
        s.json("GET", &format!("{FNS}/hello"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
