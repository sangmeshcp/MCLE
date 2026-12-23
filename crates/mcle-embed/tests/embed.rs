#![allow(clippy::unwrap_used, clippy::expect_used)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioExecutor;
use mcle_embed::{Client, Error, FaultError, FaultRule, Level, Mcle};
use serde_json::{json, Value};
use std::time::Duration;

/// A zip of `h.py` with a handler that returns its event.
const ECHO_ZIP: &str = "UEsDBBQAAAAAAAAAIVC0CHBpLgAAAC4AAAAEAAAAaC5weWRlZiBoYW5kbGVyKGV2ZW50LCBjb250ZXh0KToKICAgIHJldHVybiBldmVudApQSwECFAMUAAAAAAAAACFQtAhwaS4AAAAuAAAABAAAAAAAAAAAAAAApAEAAAAAaC5weVBLBQYAAAAAAQABADIAAABQAAAAAAA=";

async fn send(
    client: &Client,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: String,
) -> (u16, Value) {
    let mut req = http::Request::builder()
        .method(method)
        .uri(format!("{}{path}", client.url()));
    for (k, v) in headers {
        req = req.header(*k, v);
    }
    let http = hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build_http();
    let res = http
        .request(req.body(Full::new(Bytes::from(body))).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

fn signed(client: &Client, service: &str) -> (&'static str, String) {
    (
        "authorization",
        format!(
            "AWS4-HMAC-SHA256 Credential={}/20300101/us-east-1/{service}/aws4_request, \
             SignedHeaders=host, Signature=0",
            client.access_key()
        ),
    )
}

async fn sqs(client: &Client, op: &str, body: Value) -> (u16, Value) {
    let headers = [
        signed(client, "sqs"),
        ("content-type", "application/x-amz-json-1.0".into()),
        ("x-amz-target", format!("AmazonSQS.{op}")),
    ];
    send(client, "POST", "/", &headers, body.to_string()).await
}

async fn queues(client: &Client) -> usize {
    let (status, v) = sqs(client, "ListQueues", json!({})).await;
    assert_eq!(status, 200, "{v}");
    v["QueueUrls"].as_array().map_or(0, Vec::len)
}

async fn create_queue(client: &Client, name: &str) -> String {
    let (status, v) = sqs(client, "CreateQueue", json!({"QueueName": name})).await;
    assert_eq!(status, 200, "{v}");
    v["QueueUrl"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn messages_requests_and_env() {
    let mcle = Mcle::start().unwrap();
    let url = create_queue(&mcle, "jobs").await;
    sqs(
        &mcle,
        "SendMessage",
        json!({"QueueUrl": url, "MessageBody": "hello"}),
    )
    .await;
    let messages = mcle.messages(&[("service", "sqs")]).await.unwrap();
    assert_eq!(messages[0]["body"], "hello");
    let requests = mcle.requests(&[("op", "SendMessage")]).await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(mcle.mailbox().await.unwrap().is_empty());
    assert_eq!(mcle.env().await.unwrap()["AWS_ENDPOINT_URL"], mcle.url());
    assert!(mcle.ca_pem().is_some());
    mcle.assert_no_gaps(Level::L2);
}

#[tokio::test]
async fn mailbox_shows_sent_mail() {
    let mcle = Mcle::start().unwrap();
    let headers = [
        signed(&mcle, "ses"),
        ("content-type", "application/x-www-form-urlencoded".into()),
    ];
    for body in [
        "Action=VerifyEmailIdentity&EmailAddress=app%40example.com",
        "Action=SendEmail&Source=app%40example.com\
         &Destination.ToAddresses.member.1=a%40example.net\
         &Message.Subject.Data=Reset&Message.Body.Text.Data=link",
    ] {
        let (status, _) = send(&mcle, "POST", "/", &headers, body.to_string()).await;
        assert_eq!(status, 200, "{body}");
    }
    let mail = mcle.mailbox().await.unwrap();
    assert_eq!(mail.len(), 1);
    assert_eq!(mail[0]["subject"], "Reset");
    assert_eq!(mail[0]["channel"], "email");
}

/// The part of running several instances that works: resources, recorded calls, faults and
/// clocks are separate.
#[tokio::test]
async fn instances_do_not_share_state() {
    let a = Mcle::builder()
        .clock("fixed:2030-01-01T00:00:00Z")
        .start()
        .unwrap();
    let b = Mcle::start().unwrap();
    assert_ne!(a.url(), b.url());
    create_queue(&a, "same").await;
    assert_eq!(queues(&b).await, 0);
    create_queue(&b, "same").await;

    a.add_faults(vec![FaultRule {
        service: Some("sqs".into()),
        error: Some(FaultError {
            code: "Boom".into(),
            status: 500,
            message: String::new(),
        }),
        ..Default::default()
    }]);
    assert_eq!(sqs(&a, "ListQueues", json!({})).await.0, 500);
    assert_eq!(queues(&b).await, 1);
    assert!(b.faults().is_empty());

    b.reset().await.unwrap();
    a.clear_faults();
    assert_eq!(queues(&a).await, 1);
    assert_eq!(queues(&b).await, 0);

    a.advance_clock(Duration::from_secs(3600)).unwrap();
    assert!(matches!(
        b.advance_clock(Duration::from_secs(3600)),
        Err(Error::RealClock)
    ));
    let seen = |v: Vec<Value>| v.iter().filter(|r| r["op"] == "CreateQueue").count();
    assert_eq!(seen(a.requests(&[]).await.unwrap()), 1);
}

#[tokio::test]
#[should_panic(expected = "aws/athena/<unknown>: not implemented, 1 call(s)")]
async fn a_gap_is_named() {
    let mcle = Mcle::start().unwrap();
    let headers = [signed(&mcle, "athena")];
    let (status, _) = send(&mcle, "GET", "/workgroups", &headers, String::new()).await;
    assert_eq!(status, 501);
    mcle.reset().await.unwrap();
    mcle.assert_no_gaps(Level::L1);
}

#[tokio::test]
#[should_panic(expected = "recorded no calls")]
async fn no_calls_is_a_failure() {
    Mcle::start().unwrap().assert_no_gaps(Level::L2);
}

#[tokio::test]
async fn sandboxes_are_judged_separately() {
    let mcle = Mcle::start().unwrap();
    let gcp = [("x-mcle-cloud", "gcp".to_string())];
    send(&mcle, "GET", "/v1/nothing", &gcp, String::new()).await;

    let one = mcle.sandbox().await.unwrap();
    let two = mcle.sandbox().await.unwrap();
    create_queue(&one, "same").await;
    assert_eq!(queues(&two).await, 0);
    let headers = [signed(&two, "athena")];
    send(&two, "GET", "/workgroups", &headers, String::new()).await;
    // Neither the earlier default call nor the other sandbox's counts.
    one.assert_no_gaps(Level::L2);
    assert_eq!(two.gaps(Level::L2)[0].service, "athena");
    send(&mcle, "GET", "/v1/nothing", &gcp, String::new()).await;
    assert_eq!(one.gaps(Level::L2)[0].cloud, "gcp");
    assert_eq!(
        one.env().await.unwrap()["AWS_ACCESS_KEY_ID"],
        one.access_key()
    );
    one.close().await.unwrap();
    two.close().await.unwrap();
}

/// Documents a limit (RFC 0016): function history belongs to the process, not the instance.
/// Change this test when that is lifted.
#[tokio::test]
async fn invocation_history_is_process_wide() {
    let a = Mcle::start().unwrap();
    let b = Mcle::start().unwrap();
    let rest = [
        signed(&a, "lambda"),
        ("content-type", "application/json".into()),
    ];
    let function = json!({
        "FunctionName": "embed-echo",
        "Runtime": "python3.12",
        "Role": "arn:aws:iam::000000000000:role/r",
        "Handler": "h.handler",
        "Code": {"ZipFile": ECHO_ZIP},
    });
    let (status, v) = send(
        &a,
        "POST",
        "/2015-03-31/functions",
        &rest,
        function.to_string(),
    )
    .await;
    assert_eq!(status, 201, "{v}");
    let path = "/2015-03-31/functions/embed-echo/invocations";
    let (status, _) = send(&a, "POST", path, &rest, "{}".into()).await;
    assert_eq!(status, 200);
    assert_eq!(a.invocations(&[]).await.unwrap().len(), 1);
    assert_eq!(b.invocations(&[]).await.unwrap().len(), 1);
}
