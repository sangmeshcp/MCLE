#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/s3: PutBucketLifecycleConfiguration, GetBucketLifecycleConfiguration

use mcle_testkit::{TestResponse, TestServer};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_s3::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(
    s: &TestServer,
    method: &str,
    host: &str,
    path: &str,
    extra: &[(&str, &str)],
    body: &'static [u8],
) -> TestResponse {
    let mut h = vec![("host", host), ("authorization", AUTH)];
    h.extend_from_slice(extra);
    s.request(method, path, &h, body).await
}

fn text(r: &TestResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[tokio::test]
async fn virtual_hosted_requests_route_by_bucket() {
    let s = server().await;
    let vh = "data.s3.us-east-1.amazonaws.com";
    assert_eq!(call(&s, "PUT", vh, "/", &[], b"").await.status, 200);

    let chunked = [
        ("content-type", "application/json"),
        ("content-encoding", "aws-chunked"),
        ("x-amz-content-sha256", "STREAMING-UNSIGNED-PAYLOAD-TRAILER"),
        ("x-amz-trailer", "x-amz-checksum-sha256"),
    ];
    let body = b"7\r\n{\"a\":1}\r\n0\r\nx-amz-checksum-sha256:abc\r\n\r\n";
    let r = call(&s, "PUT", vh, "/dir/k.json?x-id=PutObject", &chunked, body).await;
    assert_eq!(r.status, 200, "{}", text(&r));

    let r = call(&s, "GET", vh, "/dir/k.json", &[], b"").await;
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(text(&r), "{\"a\":1}");
    assert!(r.header("content-encoding").is_none());

    let r = call(&s, "GET", vh, "/?list-type=2", &[], b"").await;
    assert!(text(&r).contains("<Key>dir/k.json</Key>"), "{}", text(&r));

    let r = call(&s, "GET", "s3.amazonaws.com", "/data/dir/k.json", &[], b"").await;
    assert_eq!(text(&r), "{\"a\":1}");
}

#[tokio::test]
async fn lifecycle_echoes_transition_size_default() {
    const SIZE: &str = "x-amz-transition-default-minimum-object-size";
    let s = server().await;
    let vh = "logs.s3.amazonaws.com";
    call(&s, "PUT", vh, "/", &[], b"").await;
    let rules = b"<LifecycleConfiguration><Rule><ID>r</ID><Status>Enabled</Status><Filter><Prefix>a/</Prefix></Filter><Expiration><Days>1</Days></Expiration></Rule></LifecycleConfiguration>";
    let r = call(
        &s,
        "PUT",
        vh,
        "/?lifecycle",
        &[(SIZE, "varies_by_storage_class")],
        rules,
    )
    .await;
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(r.header(SIZE), Some("varies_by_storage_class"));

    let r = call(&s, "GET", vh, "/?lifecycle", &[], b"").await;
    assert_eq!(r.status, 200, "{}", text(&r));
    assert_eq!(r.header(SIZE), Some("varies_by_storage_class"));
    assert!(text(&r).contains("<ID>r</ID>"));
}
