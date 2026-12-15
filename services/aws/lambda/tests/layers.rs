#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;

#[tokio::test]
async fn unmodelled_layer_ops_are_not_implemented() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_lambda::facade(host, &*a)], vec![a])
    })
    .await;
    let r = s
        .request("GET", "/2018-10-31/layers/my-layer", &[], "")
        .await;
    assert_eq!(r.status, 501);
}
