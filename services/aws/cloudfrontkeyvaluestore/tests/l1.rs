use mcle_testkit::TestServer;

#[tokio::test]
async fn starts_with_service_registered() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_cloudfrontkeyvaluestore::facade(
                host, &*adapter,
            )],
            vec![adapter],
        )
    })
    .await;
    let info = srv.info().await;
    assert!(info["services"]
        .to_string()
        .contains("cloudfrontkeyvaluestore"));
}
