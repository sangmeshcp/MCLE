use mcle_testkit::TestServer;

#[tokio::test]
async fn starts_with_service_registered() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_glue::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let info = srv.info().await;
    assert!(info["services"].to_string().contains("glue"));
}

#[tokio::test]
async fn create_table_checks_indexes_and_refuses_unsupported_members() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_glue::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    for (op, body, status) in [
        (
            "CreateDatabase",
            r#"{"DatabaseInput": {"Name": "db"}}"#,
            200,
        ),
        (
            "CreateTable",
            r#"{"DatabaseName": "db", "TableInput": {"Name": "a"}, "PartitionIndexes": []}"#,
            200,
        ),
        (
            "CreateTable",
            r#"{"DatabaseName": "db", "TableInput": {"Name": "b"}, "TransactionId": []}"#,
            400,
        ),
        (
            "CreateTable",
            r#"{"DatabaseName": "db", "TableInput": {"Name": "b"}, "PartitionIndexes": [{"IndexName": "i", "Keys": ["k"]}]}"#,
            400,
        ),
    ] {
        let target = format!("AWSGlue.{op}");
        let headers = [
            ("x-amz-target", target.as_str()),
            ("content-type", "application/x-amz-json-1.1"),
        ];
        let r = srv.request("POST", "/", &headers, body).await;
        assert_eq!(r.status, status, "{op}: {}", r.text());
    }
}
