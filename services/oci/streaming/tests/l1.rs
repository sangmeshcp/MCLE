// verifies(L1): GetWorkRequest, CreateStream, ListStreams, GetStream, UpdateStream, DeleteStream, CreateStreamPool, ListStreamPools, GetStreamPool, UpdateStreamPool, DeleteStreamPool
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

const T: &str = "ocid1.tenancy.oc1..mcle";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_oci::adapter(host);
        (vec![mcle_svc_oci_streaming::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    s.json(
        method,
        &format!("/20180418{path}"),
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
async fn pools_and_streams() {
    let s = server().await;
    let r = call(
        &s,
        "POST",
        "/streampools",
        json!({"compartmentId": T, "name": "p"}),
    )
    .await;
    let wr = r.header("opc-work-request-id").unwrap().to_string();
    let p = id(&r.json());
    assert_eq!(
        ok(&s, "GET", &format!("/workRequests/{wr}"), Value::Null).await["resources"][0]
            ["entityType"],
        "stream_pool"
    );
    assert_eq!(
        call(
            &s,
            "POST",
            "/streampools",
            json!({"compartmentId": T, "name": "p"})
        )
        .await
        .status,
        409
    );
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/streampools?compartmentId={T}"),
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
            &format!("/streampools/{p}"),
            json!({"kafkaSettings": {"numPartitions": 2}})
        )
        .await["kafkaSettings"]["numPartitions"],
        2
    );
    assert_eq!(
        ok(&s, "GET", &format!("/streampools/{p}"), Value::Null).await["name"],
        "p"
    );

    let st = ok(
        &s,
        "POST",
        "/streams",
        json!({"name": "s", "partitions": 2, "streamPoolId": p}),
    )
    .await;
    assert_eq!(st["compartmentId"], T);
    assert!(st["messagesEndpoint"]
        .as_str()
        .unwrap()
        .contains("streaming"));
    let sid = id(&st);
    let d = ok(
        &s,
        "POST",
        "/streams",
        json!({"name": "d", "partitions": 1, "compartmentId": T}),
    )
    .await;
    let default = ok(
        &s,
        "GET",
        &format!("/streampools/{}", d["streamPoolId"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(default["name"], "DefaultPool");
    assert_eq!(
        ok(
            &s,
            "GET",
            &format!("/streams?streamPoolId={p}"),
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
            &format!("/streams/{sid}"),
            json!({"freeformTags": {"a": "b"}})
        )
        .await["freeformTags"]["a"],
        "b"
    );
    assert_eq!(
        ok(&s, "GET", &format!("/streams/{sid}"), Value::Null).await["partitions"],
        2
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/streampools/{p}"), Value::Null)
            .await
            .status,
        409
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/streams/{sid}"), Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        call(&s, "DELETE", &format!("/streampools/{p}"), Value::Null)
            .await
            .status,
        204
    );
}
