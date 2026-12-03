#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): projects.locations.repositories.create, projects.locations.repositories.get, projects.locations.repositories.list, projects.locations.repositories.patch, projects.locations.repositories.delete, projects.locations.repositories.getIamPolicy, projects.locations.repositories.setIamPolicy, projects.locations.repositories.testIamPermissions

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (
            vec![mcle_svc_gcp_artifactregistry::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

const REPOS: &str = "/v1/projects/p/locations/us-central1/repositories";

#[tokio::test]
async fn repositories() {
    let s = server().await;
    let r = s
        .json(
            "POST",
            &format!("{REPOS}?repositoryId=r1"),
            &[],
            &json!({"format": "DOCKER"}),
        )
        .await;
    assert_eq!(r.json()["done"], true);
    assert_eq!(
        r.json()["response"]["name"],
        "projects/p/locations/us-central1/repositories/r1"
    );
    let r = s
        .json("GET", &format!("{REPOS}/r1"), &[], &Value::Null)
        .await
        .json();
    assert_eq!(r["mode"], "STANDARD_REPOSITORY");
    let r = s
        .json(
            "PATCH",
            &format!("{REPOS}/r1?updateMask=description"),
            &[],
            &json!({"description": "d"}),
        )
        .await;
    assert_eq!(r.json()["description"], "d");
    assert_eq!(
        s.json("GET", REPOS, &[], &Value::Null).await.json()["repositories"][0]["format"],
        "DOCKER"
    );
    let policy = json!({"policy": {"bindings": [{"role": "roles/artifactregistry.reader", "members": ["user:a@example.com"]}]}});
    assert_eq!(
        s.json("POST", &format!("{REPOS}/r1:setIamPolicy"), &[], &policy)
            .await
            .status,
        200
    );
    let r = s
        .json(
            "GET",
            &format!("{REPOS}/r1:getIamPolicy"),
            &[],
            &Value::Null,
        )
        .await;
    assert_eq!(
        r.json()["bindings"][0]["role"],
        "roles/artifactregistry.reader"
    );
    let r = s
        .json(
            "POST",
            &format!("{REPOS}/r1:testIamPermissions"),
            &[],
            &json!({"permissions": ["artifactregistry.repositories.get"]}),
        )
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(
        s.json("DELETE", &format!("{REPOS}/r1"), &[], &Value::Null)
            .await
            .json()["done"],
        true
    );
    assert_eq!(
        s.json("GET", &format!("{REPOS}/r1"), &[], &Value::Null)
            .await
            .status,
        404
    );
}
