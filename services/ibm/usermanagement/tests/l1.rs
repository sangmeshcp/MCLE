// verifies(L1): list_users, get_user_profile
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::Value;

#[tokio::test]
async fn users() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_ibm::adapter(host);
        (
            vec![mcle_svc_ibm_usermanagement::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let l = s
        .json(
            "GET",
            "/v2/accounts/a1/users",
            &[("host", "user-management.cloud.ibm.com")],
            &Value::Null,
        )
        .await;
    assert_eq!(
        (l.status, l.json()["total_results"].clone()),
        (200, 0.into())
    );
    let g = s
        .json(
            "GET",
            "/v2/accounts/a1/users/IBMid-1",
            &[("host", "user-management.cloud.ibm.com")],
            &Value::Null,
        )
        .await;
    assert_eq!(g.status, 404);
}
