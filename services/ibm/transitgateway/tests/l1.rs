// verifies(L1): list_gateway_locations, list_transit_gateways, create_transit_gateway, get_transit_gateway, update_transit_gateway, delete_transit_gateway
// verifies(L1): list_transit_gateway_connections, create_transit_gateway_connection, get_transit_gateway_connection, update_transit_gateway_connection, delete_transit_gateway_connection
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "transit.cloud.ibm.com")];
const VPC: &str = "crn:v1:bluemix:public:is:us-south:a/acc::vpc:r006-1";

#[tokio::test]
async fn gateways_and_connections() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_transitgateway::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let q = "?version=2024-01-01";
    assert!(!s
        .json("GET", &format!("/v1/locations{q}"), H, &Value::Null)
        .await
        .json()["locations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        s.json(
            "POST",
            &format!("/v1/transit_gateways{q}"),
            H,
            &json!({"name": "tg", "location": "mars"})
        )
        .await
        .status,
        400
    );
    let g = s
        .json(
            "POST",
            &format!("/v1/transit_gateways{q}"),
            H,
            &json!({"name": "tg", "location": "us-south"}),
        )
        .await;
    assert_eq!(g.status, 201);
    let g = g.json();
    let id = g["id"].as_str().unwrap().to_string();
    assert_eq!(g["status"], "available");
    let up = s
        .json(
            "PATCH",
            &format!("/v1/transit_gateways/{id}{q}"),
            H,
            &json!({"global": true}),
        )
        .await
        .json();
    assert_eq!(up["global"], true);

    let conns = format!("/v1/transit_gateways/{id}/connections{q}");
    assert_eq!(
        s.json(
            "POST",
            &conns,
            H,
            &json!({"network_type": "vpc", "network_id": "r006-1"})
        )
        .await
        .status,
        400
    );
    let c = s
        .json(
            "POST",
            &conns,
            H,
            &json!({"network_type": "vpc", "network_id": VPC, "name": "c1"}),
        )
        .await
        .json();
    let cid = c["id"].as_str().unwrap().to_string();
    assert_eq!(c["status"], "attached");
    assert_eq!(
        s.json(
            "POST",
            &conns,
            H,
            &json!({"network_type": "vpc", "network_id": VPC})
        )
        .await
        .status,
        409
    );
    let one = format!("/v1/transit_gateways/{id}/connections/{cid}{q}");
    assert_eq!(
        s.json("PATCH", &one, H, &json!({"name": "c2"}))
            .await
            .json()["name"],
        "c2"
    );
    assert_eq!(
        s.json("GET", &one, H, &Value::Null).await.json()["network_id"],
        VPC
    );
    assert_eq!(
        s.json("GET", &conns, H, &Value::Null).await.json()["connections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.json(
            "GET",
            &format!("/v1/transit_gateways/{id}{q}"),
            H,
            &Value::Null
        )
        .await
        .json()["connection_count"],
        1
    );
    assert_eq!(
        s.json(
            "DELETE",
            &format!("/v1/transit_gateways/{id}{q}"),
            H,
            &Value::Null
        )
        .await
        .status,
        409
    );
    assert_eq!(s.json("DELETE", &one, H, &Value::Null).await.status, 204);
    assert_eq!(
        s.json("GET", &format!("/v1/transit_gateways{q}"), H, &Value::Null)
            .await
            .json()["transit_gateways"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.json(
            "DELETE",
            &format!("/v1/transit_gateways/{id}{q}"),
            H,
            &Value::Null
        )
        .await
        .status,
        204
    );
    assert_eq!(
        s.json(
            "GET",
            &format!("/v1/transit_gateways/{id}{q}"),
            H,
            &Value::Null
        )
        .await
        .status,
        404
    );
}
