// verifies(L1): CreateLoadBalancer, ListLoadBalancers, GetLoadBalancer, UpdateLoadBalancer, DeleteLoadBalancer, CreateBackendSet, ListBackendSets, GetBackendSet, UpdateBackendSet, DeleteBackendSet, CreateBackend, ListBackends, GetBackend, UpdateBackend, DeleteBackend, CreateListener, UpdateListener, DeleteListener, GetWorkRequest, ListWorkRequests, ListShapes, ListPolicies, ListProtocols, GetLoadBalancerHealth, GetBackendSetHealth
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20170115{path}"),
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
        (vec![mcle_svc_oci_loadbalancer::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn load_balancers_backend_sets_and_listeners() {
    let s = server().await;
    assert_eq!(
        ok(&s, "GET", "/loadBalancerShapes", Value::Null).await[0]["name"],
        "flexible"
    );
    assert_eq!(
        ok(&s, "GET", "/loadBalancerPolicies", Value::Null)
            .await
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        ok(&s, "GET", "/loadBalancerProtocols", Value::Null).await[0]["name"],
        "HTTP"
    );
    assert_eq!(call(&s, "POST", "/loadBalancers", json!({"compartmentId": T, "displayName": "x", "shapeName": "flexible", "subnetIds": [SUBNET]})).await.status, 400);
    let r = call(&s, "POST", "/loadBalancers", json!({"compartmentId": T, "displayName": "lb", "shapeName": "flexible",
        "shapeDetails": {"minimumBandwidthInMbps": 10, "maximumBandwidthInMbps": 100}, "subnetIds": [SUBNET], "isPrivate": true})).await;
    assert_eq!(r.status, 204);
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let w = ok(
        &s,
        "GET",
        &format!("/loadBalancerWorkRequests/{wr}"),
        Value::Null,
    )
    .await;
    assert_eq!(w["lifecycleState"], "SUCCEEDED");
    let lb = w["loadBalancerId"].as_str().unwrap().to_string();
    let got = ok(&s, "GET", &format!("/loadBalancers/{lb}"), Value::Null).await;
    assert_eq!(got["ipAddresses"][0]["ipAddress"], "10.0.1.200");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/loadBalancers?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        call(
            &s,
            "PUT",
            &format!("/loadBalancers/{lb}"),
            json!({"displayName": "lb2"})
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/loadBalancers/{lb}"), Value::Null).await["displayName"],
        "lb2"
    );

    let base = format!("/loadBalancers/{lb}/backendSets");
    let set = json!({"name": "web", "policy": "ROUND_ROBIN", "healthChecker": {"protocol": "HTTP", "port": 80}});
    assert_eq!(call(&s, "POST", &base, set.clone()).await.status, 204);
    assert_eq!(call(&s, "POST", &base, set).await.status, 409);
    assert_eq!(
        ok(&s, "GET", &base, Value::Null)
            .await
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        ok(&s, "GET", &format!("{base}/web"), Value::Null).await["healthChecker"]["retries"],
        3
    );
    assert_eq!(call(&s, "PUT", &format!("{base}/web"), json!({"policy": "IP_HASH", "healthChecker": {"protocol": "TCP", "port": 80}, "backends": []})).await.status, 204);
    assert_eq!(
        ok(&s, "GET", &format!("{base}/web"), Value::Null).await["policy"],
        "IP_HASH"
    );

    let backends = format!("{base}/web/backends");
    assert_eq!(
        call(
            &s,
            "POST",
            &backends,
            json!({"ipAddress": "10.0.1.5", "port": 8080})
        )
        .await
        .status,
        204
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &backends,
            json!({"ipAddress": "10.0.1.5", "port": 8080})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(&s, "GET", &backends, Value::Null).await[0]["name"],
        "10.0.1.5:8080"
    );
    assert_eq!(
        call(
            &s,
            "PUT",
            &format!("{backends}/10.0.1.5:8080"),
            json!({"weight": 3})
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("{backends}/10.0.1.5:8080"), Value::Null).await["weight"],
        3
    );
    assert_eq!(
        ok(&s, "GET", &format!("{base}/web/health"), Value::Null).await["totalBackendCount"],
        1
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/loadBalancers/{lb}/health"),
            Value::Null
        )
        .await["status"],
        "OK"
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("{backends}/10.0.1.5:8080"),
            Value::Null
        )
        .await
        .status,
        204
    );

    let listeners = format!("/loadBalancers/{lb}/listeners");
    assert_eq!(
        call(
            &s,
            "POST",
            &listeners,
            json!({"name": "http", "defaultBackendSetName": "nope", "port": 80, "protocol": "HTTP"})
        )
        .await
        .status,
        404
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &listeners,
            json!({"name": "http", "defaultBackendSetName": "web", "port": 80, "protocol": "HTTP"})
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/loadBalancers/{lb}"), Value::Null).await["listeners"]["http"]
            ["connectionConfiguration"]["idleTimeout"],
        60
    );
    assert_eq!(
        call(
            &s,
            "PUT",
            &format!("{listeners}/http"),
            json!({"defaultBackendSetName": "web", "port": 8080, "protocol": "HTTP"})
        )
        .await
        .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/loadBalancers/{lb}"), Value::Null).await["listeners"]["http"]
            ["port"],
        8080
    );
    assert_eq!(
        call(&s, "DELETE", &format!("{base}/web"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "DELETE", &format!("{listeners}/http"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", &format!("{base}/web"), Value::Null)
            .await
            .status,
        204
    );
    assert!(
        ok(
            &s,
            "GET",
            &format!("/loadBalancers/{lb}/workRequests"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len()
            > 8
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/loadBalancers/{lb}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "GET", &format!("/loadBalancers/{lb}"), Value::Null)
            .await
            .status,
        404
    );
}
