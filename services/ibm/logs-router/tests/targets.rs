// verifies(L1): list_targets, create_target, get_target, update_target, delete_target
#![allow(clippy::unwrap_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "api.us-south.logs-router.cloud.ibm.com")];
const LOGS: &str = "crn:v1:bluemix:public:logs:us-south:a/acc:guid::";

#[tokio::test]
async fn targets_are_kept_and_checked() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_logs_router::facade(host, &*a)], vec![a])
    })
    .await;
    for bad in [
        json!({"name": "t"}),
        json!({"name": "no/slash", "destination_crn": LOGS}),
        json!({"name": "t", "destination_crn": "crn:v1:bluemix:public:kms:us-south:a/acc:g::"}),
        json!({"name": "t", "destination_crn": LOGS, "managed_by": "other"}),
    ] {
        assert_eq!(
            s.json("POST", "/v3/targets", H, &bad).await.status,
            400,
            "{bad}"
        );
    }
    let made = s
        .json(
            "POST",
            "/v3/targets",
            H,
            &json!({"name": "t", "destination_crn": LOGS}),
        )
        .await;
    assert_eq!(made.status, 201);
    let made = made.json();
    assert_eq!(made["target_type"], "cloud_logs");
    assert_eq!(made["write_status"]["status"], "success");
    assert!(made.get("region").is_none() && made.get("managed_by").is_none());
    let path = format!("/v3/targets/{}", made["id"].as_str().unwrap());

    let renamed = s
        .json("PATCH", &path, H, &json!({"name": "renamed"}))
        .await
        .json();
    assert_eq!(renamed["name"], "renamed");
    assert_eq!(renamed["destination_crn"], LOGS);
    let listed = s.json("GET", "/v3/targets", H, &Value::Null).await.json();
    assert_eq!(listed["targets"][0]["name"], "renamed");
    assert_eq!(s.json("DELETE", &path, H, &Value::Null).await.status, 204);
    for method in ["GET", "DELETE"] {
        assert_eq!(s.json(method, &path, H, &Value::Null).await.status, 404);
    }
}
