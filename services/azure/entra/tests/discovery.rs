#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_testkit::TestServer;
use serde_json::Value;

const PATH: &str = "/00000000-0000-0000-0000-000000000001/v2.0/.well-known/openid-configuration";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_azure::adapter(host);
        (vec![mcle_svc_azure_entra::facade(host, &*a)], vec![a])
    })
    .await
}

async fn discover(s: &TestServer, headers: &[(&str, &str)]) -> Value {
    let r = s.request("GET", PATH, headers, "").await;
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    serde_json::from_slice(&r.body).unwrap()
}

#[tokio::test]
async fn issuer_names_the_called_authority() {
    let s = server().await;
    let doc = discover(&s, &[("host", "login.microsoftonline.com")]).await;
    assert_eq!(
        doc["issuer"],
        "https://login.microsoftonline.com/00000000-0000-0000-0000-000000000001/v2.0"
    );
    assert_eq!(
        doc["token_endpoint"],
        "https://login.microsoftonline.com/00000000-0000-0000-0000-000000000001/oauth2/v2.0/token"
    );

    let doc = discover(&s, &[]).await;
    let issuer = doc["issuer"].as_str().unwrap();
    assert!(issuer.starts_with("http://127.0.0.1:"), "{issuer}");
}
