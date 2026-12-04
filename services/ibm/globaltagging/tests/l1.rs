// verifies(L1): attach_tag, detach_tag, list_tags, delete_tag, delete_tag_all, search
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::{json, Value};

const H: &[(&str, &str)] = &[("host", "tags.global-search-tagging.cloud.ibm.com")];
const CRN: &str = "crn:v1:bluemix:public:kms:us-south:a/acc:inst::";

#[tokio::test]
async fn tags() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (vec![mcle_svc_ibm_globaltagging::facade(host, &*a)], vec![a])
    })
    .await;
    let res = json!([{"resource_id": CRN}]);
    let a = s
        .json(
            "POST",
            "/v3/tags/attach",
            H,
            &json!({"resources": res, "tag_names": ["Env:Dev", "team"]}),
        )
        .await;
    assert_eq!(a.json()["results"][0]["is_error"], false);
    let l = s
        .json(
            "GET",
            &format!(
                "/v3/tags?attached_to={}",
                CRN.replace(':', "%3A").replace('/', "%2F")
            ),
            H,
            &Value::Null,
        )
        .await
        .json();
    assert_eq!(l["items"], json!([{"name": "env:dev"}, {"name": "team"}]));
    s.json(
        "POST",
        "/v3/tags/detach",
        H,
        &json!({"resources": res, "tag_names": ["team"]}),
    )
    .await;
    let found = s
        .json(
            "POST",
            "/v3/resources/search",
            H,
            &json!({"query": format!("crn:\"{CRN}\""), "fields": ["tags"]}),
        )
        .await
        .json();
    assert_eq!(found["items"][0]["tags"], json!(["env:dev"]));
    let d = s
        .json("DELETE", "/v3/tags/team", H, &Value::Null)
        .await
        .json();
    assert_eq!(d["results"][0]["is_error"], false);
    assert_eq!(
        s.json("DELETE", "/v3/tags", H, &Value::Null).await.status,
        200
    );
}
