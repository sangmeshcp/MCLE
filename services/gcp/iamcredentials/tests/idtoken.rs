#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L2): projects.serviceAccounts.generateIdToken
use mcle_testkit::TestServer;

#[tokio::test]
async fn id_tokens_and_auth_required() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (
            vec![mcle_svc_gcp_iamcredentials::facade(host, &*a)],
            vec![a],
        )
    })
    .await;
    let path = "/v1/projects/-/serviceAccounts/sa@p.iam.gserviceaccount.com:generateIdToken";
    let body = r#"{"audience":"https://run.app","includeEmail":true}"#;
    let anon = s
        .request("POST", path, &[("content-type", "application/json")], body)
        .await;
    assert_eq!(anon.status, 401);
    let r = s
        .request(
            "POST",
            path,
            &[
                ("content-type", "application/json"),
                ("authorization", "Bearer x.eyJlbWFpbCI6ImEifQ."),
            ],
            body,
        )
        .await;
    let claims = mcle_identity::jwt_claims(r.json()["token"].as_str().unwrap()).unwrap();
    assert_eq!(
        (claims["aud"].as_str(), claims["email"].as_str()),
        (
            Some("https://run.app"),
            Some("sa@p.iam.gserviceaccount.com")
        )
    );
    let r = s
        .request(
            "POST",
            path,
            &[
                ("content-type", "application/json"),
                ("authorization", "Bearer x.eyJlbWFpbCI6ImEifQ."),
            ],
            r#"{"audience":"https://run.app"}"#,
        )
        .await;
    let without = mcle_identity::jwt_claims(r.json()["token"].as_str().unwrap()).unwrap();
    assert!(without.get("email").is_none() && without.get("email_verified").is_none());
    assert_eq!(without["sub"], claims["sub"]);
}
