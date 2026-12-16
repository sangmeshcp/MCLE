// verifies(L1): GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20160918{path}"),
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

#[tokio::test]
async fn work_requests_recorded_by_any_service() {
    let mut wr = String::new();
    let s = TestServer::start(|host| {
        let ctx = RequestContext {
            request_id: "seed".into(),
            sandbox: SandboxId::default_id(),
            cloud: CloudId::OCI,
            service: "database".into(),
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
        let kind = Kind::new(
            "AutonomousDatabase",
            "AutonomousDatabases",
            "autonomousDatabaseId",
            "autonomousdatabase",
            "AVAILABLE",
        );
        let res = json!({"id": "ocid1.autonomousdatabase.oc1..a", "compartmentId": T});
        wr = Ocids::new(host)
            .work_request(&ctx, &kind, "CREATED", &res)
            .unwrap();
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_workrequests::facade(host, &*a)], vec![a])
    })
    .await;
    let w = ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await;
    assert_eq!(w["status"], "SUCCEEDED");
    assert_eq!(w["operationType"], "CREATE_AUTONOMOUS_DATABASE");
    assert_eq!(w["resources"][0]["entityType"], "autonomousdatabase");
    assert_eq!(w["resources"][0]["actionType"], "CREATED");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/workRequests/{wr}/errors"),
            Value::Null
        )
        .await,
        json!([])
    );
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}/logs"), Value::Null).await,
        json!([])
    );
    assert_eq!(
        call(
            &s,
            "GET",
            "/workRequests/ocid1.workrequest.oc1..nope",
            Value::Null
        )
        .await
        .status,
        404
    );
}
