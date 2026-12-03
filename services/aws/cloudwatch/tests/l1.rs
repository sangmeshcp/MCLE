// verifies(L1): PutMetricAlarm, DescribeAlarms, ListTagsForResource, TagResource, UntagResource, DeleteAlarms
use mcle_cloud_aws::cbor::{decode, encode, Kind};
use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let adapter = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_cloudwatch::facade(host, &*adapter)],
            vec![adapter],
        )
    })
    .await
}

async fn call(s: &TestServer, op: &str, body: Value) -> (TestResponse, Value) {
    let auth = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/monitoring/aws4_request, SignedHeaders=host, Signature=x";
    let r = s
        .request(
            "POST",
            &format!("/service/GraniteServiceVersion20100801/operation/{op}"),
            &[
                ("authorization", auth),
                ("content-type", "application/cbor"),
                ("smithy-protocol", "rpc-v2-cbor"),
            ],
            encode(&body, &|_| Kind::Plain),
        )
        .await;
    let v = decode(&r.body).unwrap_or(Value::Null);
    (r, v)
}

#[tokio::test]
async fn alarms_over_rpcv2_cbor() {
    let s = server().await;
    let (r, _) = call(
        &s,
        "PutMetricAlarm",
        json!({
            "AlarmName": "cpu", "MetricName": "CPUUtilization", "Namespace": "AWS/EC2",
            "ComparisonOperator": "GreaterThanThreshold", "EvaluationPeriods": 1, "Period": 60,
            "Statistic": "Average", "Threshold": 80.0, "Tags": [{"Key": "a", "Value": "1"}],
        }),
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.header("smithy-protocol"), Some("rpc-v2-cbor"));
    assert_eq!(r.header("content-type"), Some("application/cbor"));

    let (r, v) = call(&s, "DescribeAlarms", json!({"AlarmNames": ["cpu"]})).await;
    let alarm = &v["MetricAlarms"][0];
    assert_eq!(alarm["Threshold"], json!(80.0));
    assert_eq!(alarm["StateValue"], "INSUFFICIENT_DATA");
    assert!(alarm.get("Tags").is_none() && alarm.get("_Tags").is_none());
    // Timestamps go out as tag 1 (0xc1) so typed SDKs decode them.
    assert!(r.body.windows(2).any(|w| w == [b'p', 0xc1]));
    let arn = alarm["AlarmArn"].as_str().unwrap_or_default().to_string();
    assert_eq!(arn, "arn:aws:cloudwatch:us-east-1:000000000000:alarm:cpu");

    call(
        &s,
        "TagResource",
        json!({"ResourceARN": arn, "Tags": [{"Key": "a", "Value": "2"}, {"Key": "b", "Value": "3"}]}),
    )
    .await;
    call(
        &s,
        "UntagResource",
        json!({"ResourceARN": arn, "TagKeys": ["b"]}),
    )
    .await;
    let (_, v) = call(&s, "ListTagsForResource", json!({"ResourceARN": arn})).await;
    assert_eq!(v["Tags"], json!([{"Key": "a", "Value": "2"}]));

    let (_, v) = call(&s, "DescribeAlarms", json!({"AlarmNames": ["other"]})).await;
    assert_eq!(v["MetricAlarms"], json!([]));
    call(
        &s,
        "DeleteAlarms",
        json!({"AlarmNames": ["cpu", "missing"]}),
    )
    .await;
    let (_, v) = call(&s, "DescribeAlarms", json!({})).await;
    assert_eq!(v["MetricAlarms"], json!([]));

    let (r, v) = call(&s, "ListTagsForResource", json!({"ResourceARN": arn})).await;
    assert_eq!(r.status, 404);
    assert_eq!(v["__type"], "com.amazonaws.cloudwatch#ResourceNotFound");
    assert_eq!(
        r.header("x-amzn-query-error"),
        Some("ResourceNotFound;Sender")
    );
}
