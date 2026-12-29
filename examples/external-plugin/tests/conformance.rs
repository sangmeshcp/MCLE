//! MCLE's conformance kit (DESIGN.md §6.7) run against a service from outside its workspace.
use acme_notes::AcmeNotes;
use mcle_core::CoreOptions;
use mcle_gateway::{GatewayConfig, Plugins};
use mcle_sdk::{Host, IamMode, ServiceFacade};
use mcle_testkit::conformance::{self, CrudDriver};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};
use std::sync::Arc;

fn plugins(host: &Host) -> Plugins {
    let mut p = mcle_bundle::plugins(host, &["aws".into()]);
    p.services.push(Arc::new(AcmeNotes::new(host)));
    p
}

async fn server(iam: IamMode) -> TestServer {
    let cfg = GatewayConfig {
        iam,
        ..Default::default()
    };
    TestServer::start_plugins(CoreOptions::default(), cfg, plugins).await
}

/// A request signed for `service` with `key`. MCLE reads the key and the scope, and does not
/// check the signature.
async fn call(
    s: &TestServer,
    key: &str,
    service: &str,
    method: &str,
    path: &str,
    body: &str,
) -> TestResponse {
    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={key}/20260101/us-east-1/{service}/aws4_request, \
         SignedHeaders=host, Signature=0"
    );
    let content_type = if service == "iam" {
        "application/x-www-form-urlencoded"
    } else {
        "application/json"
    };
    let headers = [
        ("authorization", auth.as_str()),
        ("content-type", content_type),
    ];
    s.request(method, path, &headers, body.to_string()).await
}

async fn notes(s: &TestServer, method: &str, path: &str, body: Value) -> TestResponse {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    call(s, "test", "acme-notes", method, path, &body).await
}

struct Notes;

#[async_trait::async_trait]
impl CrudDriver for Notes {
    async fn create(&self, s: &TestServer, name: &str) -> TestResponse {
        notes(s, "POST", "/notes", json!({"name": name, "text": "one"})).await
    }
    async fn read(&self, s: &TestServer, name: &str) -> TestResponse {
        notes(s, "GET", &format!("/notes/{name}"), Value::Null).await
    }
    async fn update(&self, s: &TestServer, name: &str) -> TestResponse {
        notes(s, "PUT", &format!("/notes/{name}"), json!({"text": "two"})).await
    }
    async fn delete(&self, s: &TestServer, name: &str) -> TestResponse {
        notes(s, "DELETE", &format!("/notes/{name}"), Value::Null).await
    }
    async fn list(&self, s: &TestServer) -> TestResponse {
        notes(s, "GET", "/notes", Value::Null).await
    }
    fn listed(&self, body: &Value) -> Vec<String> {
        body["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n["name"].as_str().map(str::to_string))
            .collect()
    }
}

#[test]
fn metadata_is_complete() {
    let host = mcle_core::build_host(&CoreOptions::default()).expect("host");
    let service: Arc<dyn ServiceFacade> = Arc::new(AcmeNotes::new(&host));
    conformance::metadata(&[service]);
}

// verifies(L1): aws/acme-notes: CreateNote, GetNote, UpdateNote, DeleteNote, ListNotes
#[tokio::test]
async fn crud_lifecycle() {
    let s = server(IamMode::Audit).await;
    conformance::crud(&s, &Notes).await;
    let report = s.report().await.to_string();
    assert!(report.contains("acme-notes"), "{report}");
    s.stop().await;
}

fn element(xml: &str, name: &str) -> String {
    let start = xml.find(&format!("<{name}>")).expect(name) + name.len() + 2;
    let end = xml[start..].find('<').expect(name);
    xml[start..start + end].to_string()
}

#[tokio::test]
async fn iam_enforce_allows_and_denies() {
    let s = server(IamMode::Enforce).await;
    let iam = |body: String| {
        let s = &s;
        async move {
            let r = call(s, "test", "iam", "POST", "/", &body).await;
            assert_eq!(r.status, 200, "{}", r.text());
            r.text()
        }
    };
    iam("Action=CreateUser&Version=2010-05-08&UserName=ann".into()).await;
    let key = iam("Action=CreateAccessKey&Version=2010-05-08&UserName=ann".into()).await;
    let key = element(&key, "AccessKeyId");

    let r = call(&s, &key, "acme-notes", "GET", "/notes", "").await;
    assert_eq!(r.status, 403, "{}", r.text());

    let policy = "%7B%22Version%22%3A%222012-10-17%22%2C%22Statement%22%3A%5B%7B%22Effect%22%3A\
%22Allow%22%2C%22Action%22%3A%22acme-notes%3AListNotes%22%2C%22Resource%22%3A%22%2A%22%7D%5D%7D";
    iam(format!(
        "Action=PutUserPolicy&Version=2010-05-08&UserName=ann&PolicyName=notes&PolicyDocument={policy}"
    ))
    .await;
    let r = call(&s, &key, "acme-notes", "GET", "/notes", "").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(&s, &key, "acme-notes", "POST", "/notes", r#"{"name":"n"}"#).await;
    assert_eq!(r.status, 403, "{}", r.text());
    s.stop().await;
}
