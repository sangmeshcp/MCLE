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
    ("google.firestore.v1.Firestore", "firestore"),
    ("google.logging.v2.LoggingServiceV2", "logging"),
    ("google.logging.v2.ConfigServiceV2", "logging"),
    ("google.logging.v2.MetricsServiceV2", "logging"),
    ("google.monitoring.v3.MetricService", "monitoring"),
    ("google.monitoring.v3.AlertPolicyService", "monitoring"),
    (
        "google.monitoring.v3.NotificationChannelService",
        "monitoring",
    ),
    (
        "google.monitoring.dashboard.v1.DashboardsService",
        "monitoringv1",
    ),
    ("google.devtools.cloudtrace.v1.TraceService", "cloudtracev1"),
    ("google.devtools.cloudtrace.v2.TraceService", "cloudtrace"),
    ("google.cloud.kms.v1.KeyManagementService", "cloudkms"),
    ("google.cloud.tasks.v2.CloudTasks", "cloudtasks"),
    ("google.datastore.v1.Datastore", "datastore"),
];

/// Served methods with no REST route, answered `UNIMPLEMENTED`.
const UNSUPPORTED: &[&str] = &[
    "google.firestore.v1.Firestore/ExecutePipeline",
    "google.firestore.v1.Firestore/PartitionQuery",
];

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
            if desc.is_client_streaming() || UNSUPPORTED.contains(&method) {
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

/// `google.storage.v2` has no HTTP rules: each method is either served by the facade or left
/// `UNIMPLEMENTED` on purpose.
#[tokio::test]
async fn every_storage_method_is_served_or_listed() {
    const UNSERVED: [&str; 3] = ["LockBucketRetentionPolicy", "MoveObject", "RestoreObject"];
    let s = server().await;
    let (_, api) = gcp(&s);
    let served = service(&s, "storage").stream_ops();
    let prefix = "google.storage.v2.Storage/";
    let mut unserved: Vec<&str> = api
        .methods()
        .filter(|(m, _)| m.starts_with(prefix) && !served.iter().any(|o| o.method == *m))
        .filter_map(|(m, _)| m.strip_prefix(prefix))
        .collect();
    unserved.sort_unstable();
    assert_eq!(unserved, UNSERVED);
    assert!(served.iter().all(|o| api.method(o.method).is_some()));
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

#[tokio::test]
async fn firestore_responses_survive_protobuf() {
    let s = server().await;
    let (_, api) = gcp(&s);
    let m = |name: &str| format!("google.firestore.v1.Firestore/{name}");
    let root = "projects/p/databases/(default)/documents";
    let docs = format!("/v1/{root}");
    let fields = json!({"fields": {"s": {"stringValue": ""}, "i": {"integerValue": "0"},
        "d": {"doubleValue": "NaN"}, "n": {"nullValue": null}, "b": {"booleanValue": false},
        "t": {"timestampValue": "2026-01-01T00:00:00Z"}, "y": {"bytesValue": "aGk="},
        "r": {"referenceValue": format!("{root}/c/x")}, "a": {"arrayValue": {}},
        "m": {"mapValue": {"fields": {"g": {"geoPointValue": {"latitude": 1.5, "longitude": 0}}}}}}});
    let create = format!("{docs}/c?documentId=a");
    check(
        &s,
        &api,
        &m("CreateDocument"),
        "POST",
        &create,
        fields.clone(),
    )
    .await;
    let doc = format!("{docs}/c/a");
    check(&s, &api, &m("GetDocument"), "GET", &doc, Value::Null).await;
    check(&s, &api, &m("UpdateDocument"), "PATCH", &doc, fields).await;
    check(
        &s,
        &api,
        &m("ListDocuments"),
        "GET",
        &format!("{docs}/c"),
        Value::Null,
    )
    .await;
    let write = json!({"writes": [{"update": {"name": format!("{root}/c/b"), "fields": {}},
        "updateTransforms": [{"fieldPath": "at", "setToServerValue": "REQUEST_TIME"}]}]});
    check(
        &s,
        &api,
        &m("Commit"),
        "POST",
        &format!("{docs}:commit"),
        write.clone(),
    )
    .await;
    check(
        &s,
        &api,
        &m("BatchWrite"),
        "POST",
        &format!("{docs}:batchWrite"),
        write,
    )
    .await;
    let empty = json!({});
    check(
        &s,
        &api,
        &m("BeginTransaction"),
        "POST",
        &format!("{docs}:beginTransaction"),
        empty.clone(),
    )
    .await;
    check(
        &s,
        &api,
        &m("ListCollectionIds"),
        "POST",
        &format!("{docs}:listCollectionIds"),
        empty,
    )
    .await;
    let query = json!({"structuredQuery": {"from": [{"collectionId": "c"}]}});
    let aggregation = json!({"structuredAggregationQuery": {
        "structuredQuery": {"from": [{"collectionId": "c"}]},
        "aggregations": [{"alias": "n", "count": {}}]}});
    let get = json!({"documents": [format!("{root}/c/a"), format!("{root}/c/none")]});
    // Server-streaming methods answer an array over REST, one message per element.
    for (method, verb, body) in [
        ("RunQuery", "runQuery", query),
        ("RunAggregationQuery", "runAggregationQuery", aggregation),
        ("BatchGetDocuments", "batchGet", get),
    ] {
        let r = s.json("POST", &format!("{docs}:{verb}"), &[], &body).await;
        assert_eq!(r.status, 200, "{verb}: {}", r.text());
        for item in r.json().as_array().unwrap() {
            let desc = api.method(&m(method)).unwrap();
            desc.check_response(item.clone())
                .unwrap_or_else(|e| panic!("{method}: {e}"));
        }
    }
}

/// Runs each call over REST and collects the methods whose answer protobuf cannot hold.
/// `{token}` in a path or body is replaced by the last `name` answered.
async fn check_all(service: &str, calls: &[(&str, &str, &str, Value)]) {
    let s = server().await;
    let (_, api) = gcp(&s);
    let mut problems = Vec::new();
    for (method, verb, path, body) in calls {
        let full = format!("{service}/{method}");
        let desc = api.method(&full).unwrap_or_else(|| panic!("{full}"));
        // As the transcoder does: some paths (`/v2/entries:write`) only route by host.
        let host: &[(&str, &str)] = match desc.default_host() {
            Some("logging.googleapis.com") => &[("host", "logging.googleapis.com")],
            _ => &[],
        };
        let r = s.json(verb, path, host, body).await;
        if r.status != 200 {
            problems.push(format!("{method}: {} {}", r.status, r.text()));
            continue;
        }
        let answer = if r.text().is_empty() {
            Value::Null
        } else {
            r.json()
        };
        let items = match answer {
            Value::Array(all) if desc.is_server_streaming() => all,
            v => vec![v],
        };
        for item in items {
            if let Err(e) = desc.check_response(item) {
                problems.push(format!("{method}: {e}\n  {}", r.text()));
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

#[tokio::test]
async fn logging_responses_survive_protobuf() {
    let p = "/v2/projects/p";
    let entry = json!({"logName": "projects/p/logs/app", "resource": {"type": "global"},
        "entries": [{"textPayload": "a", "severity": "ERROR", "labels": {"k": "v"}},
            {"jsonPayload": {"n": 1, "o": {"b": true}}, "timestamp": "2026-01-01T00:00:00Z"},
            {"httpRequest": {"status": 200, "requestMethod": "GET", "latency": "1s"},
             "trace": "projects/p/traces/t", "spanId": "s", "insertId": "i"}]});
    let sink = json!({"name": "s", "destination": "storage.googleapis.com/b", "filter": "severity>=ERROR"});
    let metric = json!({"name": "m", "filter": "severity>=ERROR", "description": "d"});
    let list = json!({"resourceNames": ["projects/p"]});
    check_all(
        "google.logging.v2.LoggingServiceV2",
        &[
            (
                "WriteLogEntries",
                "POST",
                "/v2/entries:write",
                entry.clone(),
            ),
            ("ListLogEntries", "POST", "/v2/entries:list", list),
            ("ListLogs", "GET", &format!("{p}/logs"), Value::Null),
            ("DeleteLog", "DELETE", &format!("{p}/logs/app"), Value::Null),
        ],
    )
    .await;
    check_all(
        "google.logging.v2.ConfigServiceV2",
        &[
            ("CreateSink", "POST", &format!("{p}/sinks"), sink.clone()),
            ("GetSink", "GET", &format!("{p}/sinks/s"), Value::Null),
            ("ListSinks", "GET", &format!("{p}/sinks"), Value::Null),
            (
                "UpdateSink",
                "PATCH",
                &format!("{p}/sinks/s?updateMask=filter"),
                sink,
            ),
            ("DeleteSink", "DELETE", &format!("{p}/sinks/s"), Value::Null),
        ],
    )
    .await;
    check_all(
        "google.logging.v2.MetricsServiceV2",
        &[
            (
                "CreateLogMetric",
                "POST",
                &format!("{p}/metrics"),
                metric.clone(),
            ),
            (
                "GetLogMetric",
                "GET",
                &format!("{p}/metrics/m"),
                Value::Null,
            ),
            (
                "ListLogMetrics",
                "GET",
                &format!("{p}/metrics"),
                Value::Null,
            ),
            ("UpdateLogMetric", "PUT", &format!("{p}/metrics/m"), metric),
            (
                "DeleteLogMetric",
                "DELETE",
                &format!("{p}/metrics/m"),
                Value::Null,
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn monitoring_responses_survive_protobuf() {
    let p = "/v3/projects/p";
    let descriptor = json!({"type": "custom.googleapis.com/n", "metricKind": "GAUGE",
        "valueType": "INT64", "labels": [{"key": "k"}]});
    let series = json!({"timeSeries": [{"metric": {"type": "custom.googleapis.com/n", "labels": {"k": "v"}},
        "resource": {"type": "global"}, "points": [{"interval": {"endTime": "2026-01-01T00:00:00Z"},
        "value": {"int64Value": "4"}}]}]});
    let query = format!("{p}/timeSeries?filter=metric.type%3D%22custom.googleapis.com%2Fn%22&interval.startTime=2025-01-01T00:00:00Z&interval.endTime=2027-01-01T00:00:00Z");
    let kind = format!("{p}/metricDescriptors/custom.googleapis.com/n");
    check_all(
        "google.monitoring.v3.MetricService",
        &[
            (
                "CreateMetricDescriptor",
                "POST",
                &format!("{p}/metricDescriptors"),
                descriptor,
            ),
            ("GetMetricDescriptor", "GET", &kind, Value::Null),
            (
                "ListMetricDescriptors",
                "GET",
                &format!("{p}/metricDescriptors"),
                Value::Null,
            ),
            (
                "CreateTimeSeries",
                "POST",
                &format!("{p}/timeSeries"),
                series,
            ),
            ("ListTimeSeries", "GET", &query, Value::Null),
            (
                "ListMonitoredResourceDescriptors",
                "GET",
                &format!("{p}/monitoredResourceDescriptors"),
                Value::Null,
            ),
            (
                "GetMonitoredResourceDescriptor",
                "GET",
                &format!("{p}/monitoredResourceDescriptors/global"),
                Value::Null,
            ),
            ("DeleteMetricDescriptor", "DELETE", &kind, Value::Null),
        ],
    )
    .await;
}

#[tokio::test]
async fn trace_responses_survive_protobuf() {
    let span = json!({"name": "projects/p/traces/0af7651916cd43dd8448eb211c80319c/spans/b7ad6b7169203331",
        "spanId": "b7ad6b7169203331", "displayName": {"value": "op"},
        "startTime": "2026-01-01T00:00:00Z", "endTime": "2026-01-01T00:00:01Z",
        "attributes": {"attributeMap": {"k": {"stringValue": {"value": "v"}}}}});
    check_all(
        "google.devtools.cloudtrace.v2.TraceService",
        &[
            ("BatchWriteSpans", "POST", "/v2/projects/p/traces:batchWrite", json!({"spans": [span]})),
            ("CreateSpan", "POST", "/v2/projects/p/traces/0af7651916cd43dd8448eb211c80319c/spans/b7ad6b7169203332",
             json!({"name": "projects/p/traces/0af7651916cd43dd8448eb211c80319c/spans/b7ad6b7169203332",
                "spanId": "b7ad6b7169203332", "displayName": {"value": "o"},
                "startTime": "2026-01-01T00:00:00Z", "endTime": "2026-01-01T00:00:01Z"})),
        ],
    )
    .await;
    let traces = json!({"traces": [{"projectId": "p", "traceId": "1af7651916cd43dd8448eb211c80319c",
        "spans": [{"spanId": "7", "name": "v1", "startTime": "2026-01-01T00:00:00Z",
        "endTime": "2026-01-01T00:00:01Z", "labels": {"a": "b"}}]}]});
    check_all(
        "google.devtools.cloudtrace.v1.TraceService",
        &[
            ("PatchTraces", "PATCH", "/v1/projects/p/traces", traces),
            (
                "GetTrace",
                "GET",
                "/v1/projects/p/traces/1af7651916cd43dd8448eb211c80319c",
                Value::Null,
            ),
            (
                "ListTraces",
                "GET",
                "/v1/projects/p/traces?view=COMPLETE",
                Value::Null,
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn datastore_responses_survive_protobuf() {
    let p = "/v1/projects/p";
    let key = json!({"partitionId": {"projectId": "p"}, "path": [{"kind": "K", "name": "a"}]});
    let incomplete = json!({"path": [{"kind": "K"}]});
    let entity = json!({"key": key, "properties": {"s": {"stringValue": ""}, "i": {"integerValue": "0"},
        "n": {"nullValue": null}, "t": {"timestampValue": "2026-01-01T00:00:00Z"},
        "a": {"arrayValue": {"values": [{"doubleValue": "NaN"}]}},
        "e": {"entityValue": {"properties": {}}}, "x": {"booleanValue": false, "excludeFromIndexes": true}}});
    let commit = json!({"mode": "NON_TRANSACTIONAL", "mutations": [{"upsert": entity},
        {"insert": {"key": incomplete, "properties": {}}}]});
    let query = json!({"query": {"kind": [{"name": "K"}]}});
    let count = json!({"aggregationQuery": {"nestedQuery": {"kind": [{"name": "K"}]},
        "aggregations": [{"alias": "n", "count": {}}]}});
    check_all(
        "google.datastore.v1.Datastore",
        &[
            ("Commit", "POST", &format!("{p}:commit"), commit),
            (
                "Lookup",
                "POST",
                &format!("{p}:lookup"),
                json!({"keys": [key, {"path": [{"kind": "K", "name": "no"}]}]}),
            ),
            ("RunQuery", "POST", &format!("{p}:runQuery"), query),
            (
                "RunAggregationQuery",
                "POST",
                &format!("{p}:runAggregationQuery"),
                count,
            ),
            (
                "AllocateIds",
                "POST",
                &format!("{p}:allocateIds"),
                json!({"keys": [incomplete]}),
            ),
            (
                "ReserveIds",
                "POST",
                &format!("{p}:reserveIds"),
                json!({"keys": [key]}),
            ),
            (
                "BeginTransaction",
                "POST",
                &format!("{p}:beginTransaction"),
                json!({}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn kms_responses_survive_protobuf() {
    let l = "/v1/projects/p/locations/global";
    let ring = format!("{l}/keyRings/r");
    let key = format!("{ring}/cryptoKeys/k");
    let signer = format!("{ring}/cryptoKeys/sig");
    let version = format!("{signer}/cryptoKeyVersions/1");
    let digest = json!({"digest": {"sha256": "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU="}});
    check_all(
        "google.cloud.kms.v1.KeyManagementService",
        &[
            ("CreateKeyRing", "POST", &format!("{l}/keyRings?keyRingId=r"), json!({})),
            ("GetKeyRing", "GET", &ring, Value::Null),
            ("ListKeyRings", "GET", &format!("{l}/keyRings"), Value::Null),
            ("CreateCryptoKey", "POST", &format!("{ring}/cryptoKeys?cryptoKeyId=k"),
             json!({"purpose": "ENCRYPT_DECRYPT", "labels": {"a": "b"}})),
            ("GetCryptoKey", "GET", &key, Value::Null),
            ("ListCryptoKeys", "GET", &format!("{ring}/cryptoKeys"), Value::Null),
            ("UpdateCryptoKey", "PATCH", &format!("{key}?updateMask=labels"), json!({"labels": {"c": "d"}})),
            ("Encrypt", "POST", &format!("{key}:encrypt"), json!({"plaintext": "aGk="})),
            ("CreateCryptoKeyVersion", "POST", &format!("{key}/cryptoKeyVersions"), json!({})),
            ("ListCryptoKeyVersions", "GET", &format!("{key}/cryptoKeyVersions"), Value::Null),
            ("UpdateCryptoKeyPrimaryVersion", "POST", &format!("{key}:updatePrimaryVersion"), json!({"cryptoKeyVersionId": "2"})),
            ("DestroyCryptoKeyVersion", "POST", &format!("{key}/cryptoKeyVersions/1:destroy"), json!({})),
            ("RestoreCryptoKeyVersion", "POST", &format!("{key}/cryptoKeyVersions/1:restore"), json!({})),
            ("CreateCryptoKey", "POST", &format!("{ring}/cryptoKeys?cryptoKeyId=sig"),
             json!({"purpose": "ASYMMETRIC_SIGN", "versionTemplate": {"algorithm": "EC_SIGN_P256_SHA256"}})),
            ("GetCryptoKeyVersion", "GET", &version, Value::Null),
            ("GetPublicKey", "GET", &format!("{version}/publicKey"), Value::Null),
            ("AsymmetricSign", "POST", &format!("{version}:asymmetricSign"), digest),
            ("GenerateRandomBytes", "POST", &format!("{l}:generateRandomBytes"), json!({"lengthBytes": 16, "protectionLevel": "HSM"})),
            ("CreateImportJob", "POST", &format!("{ring}/importJobs?importJobId=j"),
             json!({"importMethod": "RSA_OAEP_3072_SHA256", "protectionLevel": "SOFTWARE"})),
            ("GetImportJob", "GET", &format!("{ring}/importJobs/j"), Value::Null),
            ("ListImportJobs", "GET", &format!("{ring}/importJobs"), Value::Null),
        ],
    )
    .await;
}

#[tokio::test]
async fn tasks_responses_survive_protobuf() {
    let l = "/v2/projects/p/locations/us-central1";
    let q = format!("{l}/queues/q");
    let name = "projects/p/locations/us-central1/queues/q";
    let task = json!({"task": {"name": format!("{name}/tasks/t"), "scheduleTime": "2030-01-01T00:00:00Z",
        "httpRequest": {"url": "http://127.0.0.1:1/x", "httpMethod": "POST", "body": "aGk=", "headers": {"a": "b"}}}});
    check_all(
        "google.cloud.tasks.v2.CloudTasks",
        &[
            (
                "CreateQueue",
                "POST",
                &format!("{l}/queues"),
                json!({"name": name}),
            ),
            ("GetQueue", "GET", &q, Value::Null),
            ("ListQueues", "GET", &format!("{l}/queues"), Value::Null),
            (
                "UpdateQueue",
                "PATCH",
                &format!("{q}?updateMask=retryConfig"),
                json!({"retryConfig": {"maxAttempts": 3}}),
            ),
            ("PauseQueue", "POST", &format!("{q}:pause"), json!({})),
            ("CreateTask", "POST", &format!("{q}/tasks"), task),
            ("GetTask", "GET", &format!("{q}/tasks/t"), Value::Null),
            (
                "ListTasks",
                "GET",
                &format!("{q}/tasks?responseView=FULL"),
                Value::Null,
            ),
            ("RunTask", "POST", &format!("{q}/tasks/t:run"), json!({})),
            ("ResumeQueue", "POST", &format!("{q}:resume"), json!({})),
            ("PurgeQueue", "POST", &format!("{q}:purge"), json!({})),
            (
                "GetIamPolicy",
                "POST",
                &format!("{q}:getIamPolicy"),
                json!({}),
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn dashboard_responses_survive_protobuf() {
    let boards = "/v1/projects/p/dashboards";
    let named = "/v1/projects/p/dashboards/named";
    let board = json!({"name": "projects/p/dashboards/named", "displayName": "d",
        "gridLayout": {"columns": "2", "widgets": [{"title": "t", "text": {"content": "c"}}]}});
    check_all(
        "google.monitoring.dashboard.v1.DashboardsService",
        &[
            ("CreateDashboard", "POST", boards, board),
            ("ListDashboards", "GET", boards, Value::Null),
            ("GetDashboard", "GET", named, Value::Null),
            ("DeleteDashboard", "DELETE", named, Value::Null),
        ],
    )
    .await;
}
