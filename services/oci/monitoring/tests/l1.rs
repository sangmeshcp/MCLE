// verifies(L1): CreateAlarm, ListAlarms, GetAlarm, UpdateAlarm, DeleteAlarm
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_monitoring::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180401{path}"),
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

#[tokio::test]
async fn alarms() {
    let s = server().await;
    let a = ok(&s, "POST", "/alarms", json!({"compartmentId": T, "metricCompartmentId": T, "displayName": "cpu", "namespace": "oci_computeagent", "query": "CpuUtilization[1m].mean() > 80", "severity": "CRITICAL", "destinations": [], "isEnabled": true})).await;
    let aid = id(&a);
    assert_eq!(a["resolution"], "1m");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/alarms?compartmentId={T}"),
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
            &format!("/alarms/{aid}"),
            json!({"severity": "INFO"})
        )
        .await["severity"],
        "INFO"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/alarms/{aid}"), Value::Null).await["severity"],
        "INFO"
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/alarms/{aid}"), Value::Null)
            .await
            .status,
        204
    );
}
