// verifies(L1): GetWorkRequest, ListWorkRequestErrors, ListWorkRequestLogs, CreateLogGroup, ListLogGroups, GetLogGroup, UpdateLogGroup, DeleteLogGroup, CreateLog, ListLogs, GetLog, UpdateLog, DeleteLog
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_logging::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20200531{path}"),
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

#[tokio::test]
async fn log_groups_and_logs() {
    let s = server().await;
    let r = call(
        &s,
        "POST",
        "/logGroups",
        json!({"compartmentId": T, "displayName": "g"}),
    )
    .await;
    assert_eq!(r.status, 202);
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let w = ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await;
    assert_eq!(w["operationType"], "CREATE_LOG_GROUP");
    let g = w["resources"][0]["identifier"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(w["status"], "SUCCEEDED");
    assert_eq!(w["resources"][0]["entityType"], "loggroup");
    assert_eq!(w["resources"][0]["identifier"], g.as_str());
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
            "POST",
            "/logGroups",
            json!({"compartmentId": T, "displayName": "g"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/logGroups?compartmentId={T}"),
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
            &format!("/logGroups/{g}"),
            json!({"description": "d"})
        )
        .await
        .status,
        202
    );
    assert_eq!(
        ok(&s, "GET", &format!("/logGroups/{g}"), Value::Null).await["description"],
        "d"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/logGroups/{g}"), Value::Null).await["lifecycleState"],
        "ACTIVE"
    );

    let r = call(
        &s,
        "POST",
        &format!("/logGroups/{g}/logs"),
        json!({"displayName": "l", "logType": "CUSTOM"}),
    )
    .await;
    assert_eq!(r.status, 202);
    let w = ok(
        &s,
        "GET",
        &format!("/workRequests/{}", r.header("opc-work-request-id").unwrap()),
        Value::Null,
    )
    .await;
    let lid = w["resources"][0]["identifier"]
        .as_str()
        .unwrap()
        .to_string();
    let l = ok(
        &s,
        "GET",
        &format!("/logGroups/{g}/logs/{lid}"),
        Value::Null,
    )
    .await;
    assert_eq!(l["compartmentId"], T);
    assert_eq!(l["retentionDuration"], 30);
    assert_eq!(
        call(
            &s,
            "POST",
            "/logGroups/nope/logs",
            json!({"displayName": "x", "logType": "CUSTOM"})
        )
        .await
        .status,
        404
    );
    assert_eq!(
        ok(&s, "GET", &format!("/logGroups/{g}/logs"), Value::Null)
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
            &format!("/logGroups/{g}/logs/{lid}"),
            json!({"isEnabled": false})
        )
        .await
        .status,
        202
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/logGroups/{g}/logs/{lid}"),
            Value::Null
        )
        .await["isEnabled"],
        false
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/logGroups/{g}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(
            &s,
            "DELETE",
            &format!("/logGroups/{g}/logs/{lid}"),
            Value::Null
        )
        .await
        .status,
        202
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/logGroups/{g}"), Value::Null)
            .await
            .status,
        202
    );
}
