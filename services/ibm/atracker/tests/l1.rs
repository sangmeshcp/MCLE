// verifies(L1): create_target, list_targets, get_target, replace_target, delete_target
// verifies(L1): create_route, list_routes, get_route, replace_route, delete_route
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "us-south.atracker.cloud.ibm.com")];
const COS: &str = "crn:v1:bluemix:public:cloud-object-storage:global:a/acc:inst::";

#[tokio::test]
async fn targets_and_routes() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_atracker::facade(host, &*a)], vec![a])
    })
    .await;
    let cos = json!({"endpoint": "s3.us-south.cloud-object-storage.appdomain.cloud", "target_crn": COS, "bucket": "b", "api_key": "k"});
    assert_eq!(s.json("POST", "/api/v2/targets", H, &json!({"name": "t", "target_type": "cloud_object_storage", "cos_endpoint": {"target_crn": COS}})).await.status, 400);
    let t = s
        .json(
            "POST",
            "/api/v2/targets",
            H,
            &json!({"name": "t", "target_type": "cloud_object_storage", "cos_endpoint": cos}),
        )
        .await;
    assert_eq!(t.status, 201);
    let t = t.json();
    let tid = t["id"].as_str().unwrap().to_string();
    assert!(t["cos_endpoint"].get("api_key").is_none());
    assert_eq!(t["region"], "us-south");
    assert_eq!(t["write_status"]["status"], "success");
    let rt = s
        .json(
            "PUT",
            &format!("/api/v2/targets/{tid}"),
            H,
            &json!({"name": "t2", "cos_endpoint": cos}),
        )
        .await
        .json();
    assert_eq!(rt["name"], "t2");
    assert_eq!(
        s.json("GET", &format!("/api/v2/targets/{tid}"), H, &Value::Null)
            .await
            .json()["name"],
        "t2"
    );
    assert_eq!(
        s.json("GET", "/api/v2/targets", H, &Value::Null)
            .await
            .json()["targets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    assert_eq!(
        s.json(
            "POST",
            "/api/v2/routes",
            H,
            &json!({"name": "r", "rules": [{"target_ids": ["nope"], "locations": ["*"]}]})
        )
        .await
        .status,
        400
    );
    let r = s
        .json(
            "POST",
            "/api/v2/routes",
            H,
            &json!({"name": "r", "rules": [{"target_ids": [tid], "locations": ["us-south"]}]}),
        )
        .await
        .json();
    let rid = r["id"].as_str().unwrap().to_string();
    assert_eq!(r["version"], 0);
    assert_eq!(
        s.json("DELETE", &format!("/api/v2/targets/{tid}"), H, &Value::Null)
            .await
            .status,
        409
    );
    let rr = s
        .json(
            "PUT",
            &format!("/api/v2/routes/{rid}"),
            H,
            &json!({"name": "r", "rules": [{"target_ids": [tid], "locations": ["*"]}]}),
        )
        .await
        .json();
    assert_eq!(rr["version"], 1);
    assert_eq!(
        s.json("GET", &format!("/api/v2/routes/{rid}"), H, &Value::Null)
            .await
            .json()["rules"][0]["locations"],
        json!(["*"])
    );
    assert_eq!(
        s.json("GET", "/api/v2/routes", H, &Value::Null)
            .await
            .json()["routes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        s.json("DELETE", &format!("/api/v2/routes/{rid}"), H, &Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        s.json("DELETE", &format!("/api/v2/targets/{tid}"), H, &Value::Null)
            .await
            .status,
        204
    );
    assert_eq!(
        s.json("GET", &format!("/api/v2/targets/{tid}"), H, &Value::Null)
            .await
            .status,
        404
    );
}
