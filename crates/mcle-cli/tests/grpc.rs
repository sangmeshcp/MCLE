//! RFC 0008: the descriptors, the REST route tables and the JSON facades answer with agree.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use mcle_core::CoreOptions;
use mcle_gateway::GatewayConfig;
use mcle_grpc::Api;
use mcle_sdk::{CloudAdapter, RouteRequest, ServiceFacade};
use mcle_testkit::TestServer;
use serde_json::{json, Value};
use std::sync::Arc;

/// gRPC services served by transcoding, with the MCLE service that answers them.
const SERVED: &[(&str, &str)] = &[
    (
        "google.cloud.secretmanager.v1.SecretManagerService",
        "secretmanager",
    ),
    ("google.pubsub.v1.Publisher", "pubsub"),
    ("google.pubsub.v1.Subscriber", "pubsub"),
];

/// Served methods with no REST route, answered `UNIMPLEMENTED`.
const UNSUPPORTED: &[&str] = &[];

async fn server() -> TestServer {
    TestServer::start_with(
        CoreOptions {
            seed: 3,
            ..Default::default()
        },
        GatewayConfig::default(),
        |host| {
            let p = mcle_bundle::plugins(host, &[]);
            (p.services, p.adapters)
        },
    )
    .await
}

fn gcp(s: &TestServer) -> (Arc<dyn CloudAdapter>, Api) {
    let adapter = mcle_cloud_gcp::adapter(s.gateway().host());
    let api = Api::load(adapter.grpc().unwrap()).unwrap();
    (adapter, api)
}

fn service(s: &TestServer, name: &str) -> Arc<dyn ServiceFacade> {
    s.gateway()
        .services()
        .iter()
        .find(|f| f.manifest().cloud == mcle_sdk::CloudId::GCP && f.manifest().name == name)
        .unwrap()
        .clone()
}

#[tokio::test]
async fn every_served_method_maps_to_a_route() {
    let s = server().await;
    let (_, api) = gcp(&s);
    let mut missing = Vec::new();
    for (grpc, name) in SERVED {
        let facade = service(&s, name);
        let prefix = format!("{grpc}/");
        let mut seen = 0;
        for (method, desc) in api.methods().filter(|(m, _)| m.starts_with(&prefix)) {
            seen += 1;
            if desc.is_streaming() || UNSUPPORTED.contains(&method) {
                continue;
            }
            let routed = desc.sample_calls().iter().any(|(verb, path)| {
                facade
                    .routes()
                    .find(&RouteRequest {
                        method: verb,
                        path,
                        ..Default::default()
                    })
                    .is_some()
            });
            if !routed {
                missing.push(format!("{method} {:?}", desc.sample_calls()));
            }
        }
        assert!(seen > 0, "{grpc} is not in the descriptor set");
    }
    missing.sort();
    assert!(missing.is_empty(), "{missing:#?}");
}

/// Calls the REST API and fails if the protobuf form of the answer would lose a member.
async fn check(s: &TestServer, api: &Api, method: &str, verb: &str, path: &str, body: Value) {
    let r = s.json(verb, path, &[], &body).await;
    assert_eq!(r.status, 200, "{method}: {}", r.text());
    let desc = api.method(method).unwrap_or_else(|| panic!("{method}"));
    if let Err(e) = desc.check_response(r.json()) {
        panic!("{method}: {e}\n{}", r.text());
    }
}

#[tokio::test]
async fn secret_manager_responses_survive_protobuf() {
    let s = server().await;
    let (_, api) = gcp(&s);
    let m = |name: &str| format!("google.cloud.secretmanager.v1.SecretManagerService/{name}");
    let secrets = "/v1/projects/p/secrets";
    let secret = "/v1/projects/p/secrets/s";
    let version = "/v1/projects/p/secrets/s/versions/1";
    let none = Value::Null;
    let body = json!({"replication": {"automatic": {}}, "labels": {"a": "b"}, "versionDestroyTtl": "86400s"});
    let create = format!("{secrets}?secretId=s");
    check(&s, &api, &m("CreateSecret"), "POST", &create, body).await;
    let add = json!({"payload": {"data": "aGk="}});
    check(
        &s,
        &api,
        &m("AddSecretVersion"),
        "POST",
        &format!("{secret}:addVersion"),
        add,
    )
    .await;
    for (method, verb, path) in [
        ("GetSecret", "GET", secret.to_string()),
        ("ListSecrets", "GET", secrets.to_string()),
        ("GetSecretVersion", "GET", version.to_string()),
        ("ListSecretVersions", "GET", format!("{secret}/versions")),
        ("AccessSecretVersion", "GET", format!("{version}:access")),
        ("GetIamPolicy", "GET", format!("{secret}:getIamPolicy")),
        ("DisableSecretVersion", "POST", format!("{version}:disable")),
        ("EnableSecretVersion", "POST", format!("{version}:enable")),
        ("DestroySecretVersion", "POST", format!("{version}:destroy")),
    ] {
        check(&s, &api, &m(method), verb, &path, none.clone()).await;
    }
    let policy =
        json!({"policy": {"bindings": [{"role": "roles/viewer", "members": ["user:a@b.c"]}]}});
    check(
        &s,
        &api,
        &m("SetIamPolicy"),
        "POST",
        &format!("{secret}:setIamPolicy"),
        policy,
    )
    .await;
}

#[tokio::test]
async fn pubsub_responses_survive_protobuf() {
    let s = server().await;
    let (_, api) = gcp(&s);
    let p = |name: &str| format!("google.pubsub.v1.Publisher/{name}");
    let c = |name: &str| format!("google.pubsub.v1.Subscriber/{name}");
    let topic = "/v1/projects/p/topics/t";
    let sub = "/v1/projects/p/subscriptions/s";
    let none = Value::Null;
    let full = json!({"labels": {"a": "b"}, "messageRetentionDuration": "3600s"});
    check(&s, &api, &p("CreateTopic"), "PUT", topic, full).await;
    let body = json!({"topic": "projects/p/topics/t", "enableMessageOrdering": true,
        "filter": "attributes.k = \"v\"", "retryPolicy": {"minimumBackoff": "10s"},
        "deadLetterPolicy": {"deadLetterTopic": "projects/p/topics/t", "maxDeliveryAttempts": 6}});
    check(&s, &api, &c("CreateSubscription"), "PUT", sub, body).await;
    let publish =
        json!({"messages": [{"data": "aGk=", "attributes": {"k": "v"}, "orderingKey": "o"}]});
    check(
        &s,
        &api,
        &p("Publish"),
        "POST",
        &format!("{topic}:publish"),
        publish,
    )
    .await;
    let pull = json!({"maxMessages": 5, "returnImmediately": true});
    check(&s, &api, &c("Pull"), "POST", &format!("{sub}:pull"), pull).await;
    for (method, path) in [
        (p("GetTopic"), topic.to_string()),
        (p("ListTopics"), "/v1/projects/p/topics".to_string()),
        (c("GetSubscription"), sub.to_string()),
        (
            c("ListSubscriptions"),
            "/v1/projects/p/subscriptions".to_string(),
        ),
    ] {
        check(&s, &api, &method, "GET", &path, none.clone()).await;
    }
    let update = json!({"topic": {"labels": {"c": "d"}}, "updateMask": "labels"});
    check(&s, &api, &p("UpdateTopic"), "PATCH", topic, update).await;
}
