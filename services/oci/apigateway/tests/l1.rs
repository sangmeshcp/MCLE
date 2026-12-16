// verifies(L1): GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs, CreateGateway, ListGateways, GetGateway, UpdateGateway, DeleteGateway, CreateDeployment, ListDeployments, GetDeployment, UpdateDeployment, DeleteDeployment
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20190501{path}"),
        &[("opc-client-info", "mcle-test")],
        &body,
    )
    .await
}

async fn ok(s: &TestServer, method: &str, path: &str, body: Value) -> Value {
    let r = call(s, method, path, body).await;
    assert_eq!(r.status, 200, "{method} {path}: {:?}", r.json());
    r.json()
}

fn id(v: &Value) -> String {
    v["id"].as_str().unwrap().to_string()
}

use mcle_cloud_oci::ocid::{Kind, Ocids};
use mcle_sdk::{CloudId, Principal, RequestContext, SandboxId, Scope};

const VCN: &str = "ocid1.vcn.oc1.us-ashburn-1.v";
const SUBNET: &str = "ocid1.subnet.oc1.us-ashburn-1.s";

/// A server whose store already holds the core VCN and subnet resources refer to.
async fn server() -> TestServer {
    TestServer::start(|host| {
        let ctx = RequestContext {
            request_id: "seed".into(),
            sandbox: SandboxId::default_id(),
            cloud: CloudId::OCI,
            service: "core".into(),
            op: "seed".into(),
            principal: Principal::anonymous(),
            scope: Scope::Oci {
                tenancy: T.into(),
                compartment: T.into(),
                region: "us-ashburn-1".into(),
            },
            public_base_url: String::new(),
            protocol: String::new(),
            api_version: None,
        };
        let o = Ocids::new(host);
        for (id, kind) in [
            (VCN, Kind::new("Vcn", "Vcns", "vcnId", "vcn", "AVAILABLE")),
            (
                SUBNET,
                Kind::new("Subnet", "Subnets", "subnetId", "subnet", "AVAILABLE"),
            ),
        ] {
            let body = json!({"id": id, "compartmentId": T, "cidrBlock": "10.0.1.0/24"});
            o.create(&ctx, &kind, body.as_object().unwrap().clone())
                .unwrap();
        }
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_apigateway::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn gateways_and_deployments() {
    let s = server().await;
    let r = call(
        &s,
        "POST",
        "/gateways",
        json!({"compartmentId": T, "endpointType": "PUBLIC", "subnetId": SUBNET}),
    )
    .await;
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let gw = r.json();
    let gid = id(&gw);
    assert!(gw["hostname"]
        .as_str()
        .unwrap()
        .ends_with(".apigateway.us-ashburn-1.oci.customer-oci.com"));
    assert_eq!(gw["ipAddresses"][0]["ipAddress"], "10.0.1.50");
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await["resources"][0]
            ["entityType"],
        "gateway"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/workRequests/{wr}/errors"),
            Value::Null
        )
        .await,
        json!({"items": []})
    );
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}/logs"), Value::Null).await,
        json!({"items": []})
    );
    assert_eq!(
        call(
            &s,
            "POST",
            "/gateways",
            json!({"compartmentId": T, "endpointType": "PUBLIC", "subnetId": "nope"})
        )
        .await
        .status,
        404
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/gateways?compartmentId={T}"),
            Value::Null
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/gateways/{gid}"),
            json!({"displayName": "g"})
        )
        .await["displayName"],
        "g"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/gateways/{gid}"), Value::Null).await["displayName"],
        "g"
    );

    let spec = json!({"routes": [{"path": "/x", "methods": ["GET"], "backend": {"type": "STOCK_RESPONSE_BACKEND", "status": 200}}]});
    let d = ok(
        &s,
        "POST",
        "/deployments",
        json!({"compartmentId": T, "gatewayId": gid, "pathPrefix": "/v1", "specification": spec}),
    )
    .await;
    let did = id(&d);
    assert_eq!(
        d["endpoint"],
        format!("https://{}/v1", gw["hostname"].as_str().unwrap())
    );
    assert_eq!(call(&s, "POST", "/deployments", json!({"compartmentId": T, "gatewayId": gid, "pathPrefix": "/v1", "specification": spec})).await.status, 409);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/deployments?compartmentId={T}&gatewayId={gid}"),
            Value::Null
        )
        .await["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/deployments/{did}"),
            json!({"displayName": "d"})
        )
        .await["displayName"],
        "d"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/deployments/{did}"), Value::Null).await["displayName"],
        "d"
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/gateways/{gid}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/deployments/{did}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/gateways/{gid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/gateways/{gid}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
}
