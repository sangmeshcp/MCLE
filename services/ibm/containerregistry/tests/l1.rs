// verifies(L1): list_namespaces, list_namespace_details, create_namespace, assign_namespace, delete_namespace
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "us.icr.io"), ("account", "acc")];

#[tokio::test]
async fn namespaces() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_containerregistry::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    assert_eq!(
        s.json("PUT", "/api/v1/namespaces/ab", H, &Value::Null)
            .await
            .status,
        400
    );
    let c = s
        .json("PUT", "/api/v1/namespaces/team-a", H, &Value::Null)
        .await;
    assert_eq!(c.status, 201);
    assert!(c.json()["crn"]
        .as_str()
        .unwrap()
        .contains(":container-registry:us-south:"));
    assert_eq!(
        s.json("PUT", "/api/v1/namespaces/team-a", H, &Value::Null)
            .await
            .status,
        200
    );
    assert_eq!(
        s.json("GET", "/api/v1/namespaces", H, &Value::Null)
            .await
            .json(),
        json!(["team-a"])
    );
    let de = s
        .json(
            "GET",
            "/api/v1/namespaces",
            &[("host", "de.icr.io")],
            &Value::Null,
        )
        .await;
    assert_eq!(de.json(), json!([]));
    let mut h = H.to_vec();
    h.push(("x-auth-resource-group", "rg2"));
    assert_eq!(
        s.json("PATCH", "/api/v1/namespaces/team-a", &h, &Value::Null)
            .await
            .status,
        200
    );
    let d = s
        .json("GET", "/api/v1/namespaces/details", H, &Value::Null)
        .await
        .json();
    assert_eq!(d[0]["resource_group"], "rg2");
    assert_eq!(d[0]["name"], "team-a");
    assert_eq!(
        s.json("DELETE", "/api/v1/namespaces/team-a", H, &Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        s.json("DELETE", "/api/v1/namespaces/team-a", H, &Value::Null)
            .await
            .status,
        404
    );
}
