// verifies(L1): CreateDbSystem, ListDbSystems, GetDbSystem, UpdateDbSystem, DeleteDbSystem, StartDbSystem, StopDbSystem, ListShapes, ListVersions
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20190415{path}"),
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
        (vec![mcle_svc_oci_mysql::facade(host, &*a)], vec![a])
    })
    .await
}

#[tokio::test]
async fn db_systems() {
    let s = server().await;
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/shapes?compartmentId={T}"),
            Value::Null
        )
        .await[0]["name"],
        "MySQL.2"
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/versions?compartmentId={T}"),
            Value::Null
        )
        .await[0]["versionFamily"],
        "8"
    );
    let new = |shape: &str| {
        json!({"compartmentId": T, "subnetId": SUBNET, "shapeName": shape, "availabilityDomain": "AD-1",
        "adminUsername": "admin", "adminPassword": "x", "hostnameLabel": "db"})
    };
    assert_eq!(
        call(&s, "POST", "/dbSystems", new("MySQL.Nope"))
            .await
            .status,
        400
    );
    let d = ok(&s, "POST", "/dbSystems", new("MySQL.2")).await;
    let did = id(&d);
    assert!(d.get("adminPassword").is_none());
    assert_eq!(d["ipAddress"], "10.0.1.100");
    assert_eq!(d["endpoints"][0]["port"], 3306);
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/dbSystems?compartmentId={T}"),
            Value::Null
        )
        .await
        .as_array()
        .unwrap()
        .len(),
        1
    );
    assert_eq!(
        ok(
            &s,
            "PUT",
            &format!("/dbSystems/{did}"),
            json!({"displayName": "d"})
        )
        .await["displayName"],
        "d"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/dbSystems/{did}"), Value::Null).await["displayName"],
        "d"
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/dbSystems/{did}/actions/stop"),
            json!({"shutdownType": "FAST"})
        )
        .await
        .status,
        202
    );
    assert_eq!(
        ok(&s, "GET", &format!("/dbSystems/{did}"), Value::Null).await["lifecycleState"],
        "INACTIVE"
    );
    assert_eq!(
        call(
            &s,
            "POST",
            &format!("/dbSystems/{did}/actions/start"),
            Value::Null
        )
        .await
        .status,
        202
    );
    ok(
        &s,
        "PUT",
        &format!("/dbSystems/{did}"),
        json!({"deletionPolicy": {"isDeleteProtected": true}}),
    )
    .await;
    assert_eq!(
        call(&s, "DELETE", &format!("/dbSystems/{did}"), Value::Null)
            .await
            .status,
        409
    );
    ok(
        &s,
        "PUT",
        &format!("/dbSystems/{did}"),
        json!({"deletionPolicy": {"isDeleteProtected": false}}),
    )
    .await;
    assert_eq!(
        call(&s, "DELETE", &format!("/dbSystems/{did}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        ok(&s, "GET", &format!("/dbSystems/{did}"), Value::Null).await["lifecycleState"],
        "DELETED"
    );
}
