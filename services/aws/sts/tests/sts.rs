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

async fn assume_web(s: &TestServer, token: &str) -> mcle_testkit::TestResponse {
    let body = format!(
        "Action=AssumeRoleWithWebIdentity&Version=2011-06-15&RoleArn=arn:aws:iam::111122223333:role/gha&WebIdentityToken={token}"
    );
    s.request("POST", "/", &[FORM], body).await
}

#[tokio::test]
async fn web_identity_session_name_falls_back_to_token_claim() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_sts::facade(host, &*a)], vec![a])
    })
    .await;
    let ok = assume_web(&s, "eyJhbGciOiJub25lIn0.eyJpc3MiOiJodHRwczovL3Rva2VuLmFjdGlvbnMuZ2l0aHVidXNlcmNvbnRlbnQuY29tIiwic3ViIjoicmVwbzpvL3IiLCJhdWQiOiJzdHMuYW1hem9uYXdzLmNvbSIsImh0dHBzOi8vYXdzLmFtYXpvbi5jb20vcm9sZV9zZXNzaW9uX25hbWUiOiJmcm9tLWNsYWltIn0.").await;
    assert_eq!(ok.status, 200);
    assert!(ok.text().contains("assumed-role/gha/from-claim"));
    let bad = assume_web(&s, "eyJhbGciOiJub25lIn0.eyJpc3MiOiJodHRwczovL3Rva2VuLmFjdGlvbnMuZ2l0aHVidXNlcmNvbnRlbnQuY29tIiwic3ViIjoicmVwbzpvL3IiLCJhdWQiOiJzdHMuYW1hem9uYXdzLmNvbSIsImh0dHBzOi8vYXdzLmFtYXpvbi5jb20vcm9sZV9zZXNzaW9uX25hbWUiOiJiYWQvbmFtZSJ9.").await;
    assert_eq!(bad.status, 400);
    assert!(bad.text().contains("InvalidIdentityToken"));
}

// verifies(L2): aws/sts: GetSessionToken
#[tokio::test]
async fn a_session_token_taken_by_a_service_keeps_its_role() {
    use mcle_cloud_aws::targets::{self, Call};
    use mcle_sdk::SandboxId;

    let host = std::sync::OnceLock::new();
    let _server = TestServer::start(|h| {
        let _ = host.set(h.clone());
        let a = mcle_cloud_aws::adapter(h);
        (vec![mcle_svc_aws_sts::facade(h, &*a)], vec![a])
    })
    .await;
    let host = host.get().unwrap();
    let role = "arn:aws:iam::000000000000:role/worker";
    let arn = "arn:aws:states:us-east-1:000000000000:execution:m:e";
    let sandbox = SandboxId::default();
    let who = targets::As {
        sandbox: &sandbox,
        principal: targets::role_principal(role, "states", "e", arn),
        origin: targets::resource_id(arn),
        depth: 1,
    };
    let call = Call::new(
        "sts",
        "GetSessionToken",
        serde_json::json!({"Action": "GetSessionToken"}),
    );
    let out = targets::invoke(host, who, arn, call).await.unwrap();
    let text = String::from_utf8(targets::response_bytes(&out).to_vec()).unwrap();
    let key = text
        .split_once("<AccessKeyId>")
        .and_then(|(_, rest)| rest.split_once("</AccessKeyId>"))
        .unwrap()
        .0;
    let session = mcle_cloud_aws::sessions::lookup(host, key).unwrap();
    assert_eq!(session.role_arn.as_deref(), Some(role));
    assert_eq!(
        session.arn,
        "arn:aws:sts::000000000000:assumed-role/worker/e"
    );
}
