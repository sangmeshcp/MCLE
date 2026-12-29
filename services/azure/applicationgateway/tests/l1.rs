use mcle_testkit::TestServer;

#[tokio::test]
async fn starts_with_service_registered() {
    let srv = TestServer::start(|host| {
        let adapter = mcle_cloud_azure::adapter(host);
        (
            vec![mcle_svc_azure_applicationgateway::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await;
    let info = srv.info().await;
    assert!(info["services"].to_string().contains("applicationgateway"));
}
