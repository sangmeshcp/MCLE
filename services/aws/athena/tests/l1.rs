use mcle_testkit::TestServer;

#[tokio::test]
async fn starts_with_service_registered() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_athena::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let info = srv.info().await;
    assert!(info["services"].to_string().contains("athena"));
}

/// Released Go and Java clients still speak awsJson1_1; newer ones speak restJson1.
#[tokio::test]
async fn answers_the_older_protocol() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_athena::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    for (op, body) in [
        ("CreateWorkGroup", r#"{"Name": "old"}"#),
        ("GetWorkGroup", r#"{"WorkGroup": "old"}"#),
    ] {
        let target = format!("AmazonAthena.{op}");
        let headers = [
            ("x-amz-target", target.as_str()),
            ("content-type", "application/x-amz-json-1.1"),
        ];
        let r = srv.request("POST", "/", &headers, body).await;
        assert_eq!(r.status, 200, "{op}: {}", r.text());
    }
}
