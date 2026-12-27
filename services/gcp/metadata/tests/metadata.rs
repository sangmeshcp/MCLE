#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L2): numericProjectId, instanceId, zone, listServiceAccounts, serviceAccountScopes, serviceAccountIdentity
use mcle_testkit::TestServer;

const MF: (&str, &str) = ("metadata-flavor", "Google");

#[tokio::test]
async fn metadata_paths() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_gcp::adapter(host);
        (vec![mcle_svc_gcp_metadata::facade(host, &*a)], vec![a])
    })
    .await;
    let base = "/computeMetadata/v1";
    let get = |p: String| {
        let s = &s;
        async move { s.request("GET", &p, &[MF], "").await }
    };
    let ping = get("/".into()).await;
    assert_eq!(ping.header("metadata-flavor"), Some("Google"));
    assert_eq!(
        get(format!("{base}/project/numeric-project-id"))
            .await
            .text(),
        mcle_cloud_gcp::project_number("mcle-project")
    );
    assert_eq!(
        get(format!("{base}/instance/id")).await.text(),
        "1234567890123456789"
    );
    assert!(get(format!("{base}/instance/zone"))
        .await
        .text()
        .ends_with("/zones/us-central1-a"));
    assert!(get(format!("{base}/instance/service-accounts/"))
        .await
        .text()
        .starts_with("default/\n"));
    assert!(
        get(format!("{base}/instance/service-accounts/default/scopes"))
            .await
            .text()
            .contains("cloud-platform")
    );
    let id = get(format!(
        "{base}/instance/service-accounts/default/identity?audience=https://svc"
    ))
    .await
    .text();
    assert_eq!(
        mcle_identity::jwt_claims(&id).unwrap()["aud"],
        "https://svc"
    );
    assert_eq!(
        get(format!("{base}/instance/service-accounts/nobody@x/email"))
            .await
            .status,
        404
    );
    assert_eq!(
        s.request(
            "GET",
            &format!("{base}/project/project-id"),
            &[("x-mcle-cloud", "gcp")],
            ""
        )
        .await
        .status,
        403
    );
}
