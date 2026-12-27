#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L2): tokeninfoPost
// verifies(L1): tokeninfoV2
use mcle_testkit::TestServer;

#[tokio::test]
async fn tokeninfo_via_post_and_id_token_grant() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_oauth2::facade(host, &*a)], vec![a])
    })
    .await;
    let form = ("content-type", "application/x-www-form-urlencoded");
    // Unsigned assertion: {"iss":"a@p.iam.gserviceaccount.com","scope":"s"} / with target_audience.
    let at =
        "eyJhbGciOiJub25lIn0.eyJpc3MiOiJhQHAuaWFtLmdzZXJ2aWNlYWNjb3VudC5jb20iLCJzY29wZSI6InMifQ.";
    let tok = s
        .request(
            "POST",
            "/token",
            &[form],
            format!(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={at}"
            ),
        )
        .await
        .json();
    let access = tok["access_token"].as_str().unwrap().to_string();
    let info = s
        .request(
            "POST",
            "/tokeninfo",
            &[form],
            format!("access_token={access}"),
        )
        .await
        .json();
    assert_eq!(info["email"], "a@p.iam.gserviceaccount.com");
    let v2 = s
        .request(
            "GET",
            &format!("/oauth2/v2/tokeninfo?access_token={access}"),
            &[],
            "",
        )
        .await
        .json();
    assert_eq!(v2["audience"], "a@p.iam.gserviceaccount.com");
    assert!(v2["expires_in"].is_u64());
    assert!(v2.get("email").is_none(), "no email scope");
    let it = "eyJhbGciOiJub25lIn0.eyJpc3MiOiJhQHAuaWFtLmdzZXJ2aWNlYWNjb3VudC5jb20iLCJ0YXJnZXRfYXVkaWVuY2UiOiJodHRwczovL3N2YyJ9.";
    let id = s
        .request(
            "POST",
            "/token",
            &[form],
            format!(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={it}"
            ),
        )
        .await
        .json();
    assert_eq!(
        mcle_identity::jwt_claims(id["id_token"].as_str().unwrap()).unwrap()["aud"],
        "https://svc"
    );
}
