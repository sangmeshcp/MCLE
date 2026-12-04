// verifies(L1): get_bucket_config, update_bucket_config
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_cloud_ibm::records::NS;
use mcle_sdk::{SandboxId, Store};
use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "config.cloud-object-storage.cloud.ibm.com")];

#[tokio::test]
async fn bucket_config() {
    let s = TestServer::start(|host| {
        let b = json!({"name": "b1", "crn": "crn:v1:bluemix:public:cloud-object-storage:global:a/acc:g:bucket:b1",
            "created": "2026-01-01T00:00:00Z", "_instance": "g", "_instance_crn": "crn:v1:bluemix:public:cloud-object-storage:global:a/acc:g::"});
        Store::new(host.state.clone(), NS)
            .put(&SandboxId::default(), "cos.bucket/b1", &b)
            .unwrap();
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_cosconfig::facade(host, &*a)], vec![a])
    })
    .await;
    assert_eq!(
        s.json("GET", "/v1/b/none", H, &Value::Null).await.status,
        404
    );
    let r = s.json("GET", "/v1/b/b1", H, &Value::Null).await;
    assert_eq!(r.status, 200);
    let etag = r.header("etag").unwrap().to_string();
    let b = r.json();
    assert_eq!(b["service_instance_id"], "g");
    assert!(b.get("hard_quota").is_none());

    assert_eq!(
        s.json("PATCH", "/v1/b/b1", H, &json!({"hard_quota": -1}))
            .await
            .status,
        400
    );
    let patch = json!({"hard_quota": 1024, "firewall": {"allowed_ip": ["10.0.0.0/8"]}});
    assert_eq!(s.json("PATCH", "/v1/b/b1", H, &patch).await.status, 204);
    let b = s.json("GET", "/v1/b/b1", H, &Value::Null).await.json();
    assert_eq!(b["hard_quota"], 1024);
    assert_eq!(b["firewall"]["allowed_ip"][0], "10.0.0.0/8");

    let stale = [H[0], ("if-match", etag.as_str())];
    assert_eq!(
        s.json("PATCH", "/v1/b/b1", &stale, &json!({"hard_quota": 1}))
            .await
            .status,
        412
    );
    assert_eq!(
        s.json("PATCH", "/v1/b/b1", H, &json!({"firewall": null}))
            .await
            .status,
        204
    );
    assert!(s
        .json("GET", "/v1/b/b1", H, &Value::Null)
        .await
        .json()
        .get("firewall")
        .is_none());
}
