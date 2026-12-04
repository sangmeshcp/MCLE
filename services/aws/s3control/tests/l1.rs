// verifies(L1): ListTagsForResource, TagResource, UntagResource
use mcle_engine_crud::CrudEngine;
use mcle_sdk::{CrudTarget, SandboxId};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::json;

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=x";
const TAGS: &str = "/v20180820/tags/arn%3Aaws%3As3%3A%3A%3Ab1";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_s3control::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await
}

async fn call(s: &TestServer, method: &str, path: &str, body: &str) -> TestResponse {
    s.request(
        method,
        path,
        &[
            ("authorization", AUTH),
            ("x-amz-account-id", "000000000000"),
        ],
        body.as_bytes().to_vec(),
    )
    .await
}

fn text(r: &TestResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[tokio::test]
async fn bucket_tags_are_shared_with_s3() {
    let s = server().await;
    assert_eq!(call(&s, "GET", TAGS, "").await.status, 404);
    let id = "000000000000/us-east-1/b1";
    let engine = CrudEngine::new(s.gateway().host());
    let target = CrudTarget {
        id: id.into(),
        name: "b1".into(),
        parent: String::new(),
    };
    // Stored by CreateBucket in the S3 shape: TagSet as a list.
    let body = json!({"Tagging": {"TagSet": [{"Key": "made", "Value": "at-create"}]}});
    engine
        .create(&SandboxId::default(), "bucket", &target, body)
        .unwrap();
    let r = call(&s, "GET", TAGS, "").await;
    assert_eq!(r.status, 200);
    assert!(
        text(&r).contains("<Key>made</Key><Value>at-create</Value>"),
        "{}",
        text(&r)
    );

    let tag = r#"<TagResourceRequest xmlns="http://awss3control.amazonaws.com/doc/2018-08-20/"><Tags><Tag><Key>env</Key><Value>dev</Value></Tag><Tag><Key>team</Key><Value>a&amp;b</Value></Tag></Tags></TagResourceRequest>"#;
    assert_eq!(call(&s, "POST", TAGS, tag).await.status, 204);
    let r = call(&s, "GET", TAGS, "").await;
    assert!(text(&r).contains("<Key>env</Key><Value>dev</Value>"));
    assert!(text(&r).contains("<Value>a&amp;b</Value>"));
    let rec = engine.get(&SandboxId::default(), "bucket", id).unwrap();
    assert_eq!(
        rec.body["Tagging"]["TagSet"].as_array().map(Vec::len),
        Some(3)
    );

    let r = call(&s, "DELETE", &format!("{TAGS}?tagKeys=env"), "").await;
    assert_eq!(r.status, 204);
    let r = call(&s, "GET", TAGS, "").await;
    assert!(!text(&r).contains("env") && text(&r).contains("team"));
    assert_eq!(
        call(
            &s,
            "GET",
            "/v20180820/tags/arn%3Aaws%3As3%3A%3A%3Ab1%2Fobj",
            ""
        )
        .await
        .status,
        400
    );
}
