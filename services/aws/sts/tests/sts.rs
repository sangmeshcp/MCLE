#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;

const FORM: (&str, &str) = ("content-type", "application/x-www-form-urlencoded");

#[tokio::test]
async fn query_protocol_envelopes() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_sts::facade(host, &*a)], vec![a])
    })
    .await;
    let r = s
        .request(
            "POST",
            "/",
            &[FORM],
            "Action=GetCallerIdentity&Version=2011-06-15",
        )
        .await;
    assert_eq!(r.status, 200);
    assert!(r.text().starts_with("<GetCallerIdentityResponse xmlns=\"https://sts.amazonaws.com/doc/2011-06-15/\"><GetCallerIdentityResult>"));
    let e = s
        .request(
            "POST",
            "/",
            &[FORM],
            "Action=AssumeRole&Version=2011-06-15&RoleSessionName=x",
        )
        .await;
    assert_eq!(e.status, 400);
    assert!(e.text().contains("<Code>ValidationError</Code>"));
    let l0 = s
        .request(
            "POST",
            "/",
            &[FORM],
            "Action=GetFederationToken&Version=2011-06-15&Name=n",
        )
        .await;
    assert_eq!(l0.status, 501);
}
