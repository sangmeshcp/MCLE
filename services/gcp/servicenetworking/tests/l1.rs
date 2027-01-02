#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): services.connections.create, services.connections.list, services.connections.patch, services.connections.deleteConnection, operations.get

use mcle_testkit::TestServer;
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (
            vec![mcle_svc_gcp_servicenetworking::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

const CONN: &str = "/v1/services/servicenetworking.googleapis.com/connections";

#[tokio::test]
async fn connections() {
    let s = server().await;
    let body =
        json!({"network": "projects/p/global/networks/vpc", "reservedPeeringRanges": ["r1"]});
    let op = s.json("POST", CONN, &[], &body).await.json();
    assert_eq!(op["done"], true, "{op}");
    assert_eq!(
        op["response"]["peering"],
        "servicenetworking-googleapis-com"
    );
    let name = op["name"].as_str().unwrap();
    assert_eq!(
        s.json(
            "GET",
            &format!("/v1/{name}"),
            &[("host", "servicenetworking.googleapis.com")],
            &Value::Null
        )
        .await
        .json()["done"],
        true
    );

    let l = s
        .json(
            "GET",
            &format!("{CONN}?network=projects/123/global/networks/vpc"),
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(l["connections"][0]["reservedPeeringRanges"], json!(["r1"]));
    let other = s
        .json(
            "GET",
            &format!("{CONN}?network=projects/123/global/networks/other"),
            &[],
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(other["connections"], json!([]));

    let patch = json!({"network": "projects/123/global/networks/vpc", "reservedPeeringRanges": ["r1", "r2"]});
    let r = s
        .json(
            "PATCH",
            &format!("{CONN}/-?updateMask=reservedPeeringRanges&force=true"),
            &[],
            &patch,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.json());
    let l = s.json("GET", CONN, &[], &Value::Null).await.json();
    assert_eq!(
        l["connections"][0]["reservedPeeringRanges"],
        json!(["r1", "r2"])
    );

    let del = json!({"consumerNetwork": "projects/123/global/networks/vpc"});
    let r = s
        .json(
            "POST",
            &format!("{CONN}/servicenetworking-googleapis-com:deleteConnection"),
            &[],
            &del,
        )
        .await;
    assert_eq!(r.json()["done"], true, "{}", r.json());
    assert_eq!(
        s.json("GET", CONN, &[], &Value::Null).await.json()["connections"],
        json!([])
    );
    assert_eq!(
        s.json(
            "GET",
            "/v1/operations/nope",
            &[("host", "servicenetworking.googleapis.com")],
            &Value::Null
        )
        .await
        .status,
        404
    );
}
