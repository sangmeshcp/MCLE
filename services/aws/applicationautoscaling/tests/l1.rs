#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/applicationautoscaling: TagResource, UntagResource, DescribeScalingActivities

use mcle_testkit::{TestResponse, TestServer};
use serde_json::{json, Value};

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (
            vec![mcle_svc_aws_applicationautoscaling::facade(host, &*a)],
            vec![a],
        )
    })
    .await
}

async fn call(s: &TestServer, op: &str, body: Value) -> TestResponse {
    let target = format!("AnyScaleFrontendService.{op}");
    let h = [
        ("x-amz-target", target.as_str()),
        ("content-type", "application/x-amz-json-1.1"),
    ];
    s.request("POST", "/", &h, body.to_string()).await
}

fn target() -> Value {
    json!({
        "ServiceNamespace": "ecs",
        "ResourceId": "service/c1/s1",
        "ScalableDimension": "ecs:service:DesiredCount",
    })
}

#[tokio::test]
async fn targets_policies_and_tags() {
    let s = server().await;
    let r = call(&s, "RegisterScalableTarget", target()).await;
    assert_eq!(r.json()["__type"], "ValidationException");

    let mut t = target();
    t["MinCapacity"] = json!(1);
    t["MaxCapacity"] = json!(4);
    t["Tags"] = json!({"a": "1", "b": "2"});
    let arn = call(&s, "RegisterScalableTarget", t).await.json()["ScalableTargetARN"]
        .as_str()
        .unwrap()
        .to_string();

    let mut update = target();
    update["MaxCapacity"] = json!(8);
    let again = call(&s, "RegisterScalableTarget", update).await.json();
    assert_eq!(again["ScalableTargetARN"], arn);
    let d = call(
        &s,
        "DescribeScalableTargets",
        json!({"ServiceNamespace": "ecs"}),
    )
    .await
    .json();
    let st = &d["ScalableTargets"][0];
    assert_eq!(
        (st["MinCapacity"].as_i64(), st["MaxCapacity"].as_i64()),
        (Some(1), Some(8))
    );
    assert!(st["RoleARN"].as_str().unwrap().ends_with("ECSService"));
    let other = call(
        &s,
        "DescribeScalableTargets",
        json!({"ServiceNamespace": "dynamodb"}),
    )
    .await
    .json();
    assert_eq!(other["ScalableTargets"], json!([]));

    call(
        &s,
        "TagResource",
        json!({"ResourceARN": arn, "Tags": {"c": "3"}}),
    )
    .await;
    call(
        &s,
        "UntagResource",
        json!({"ResourceARN": arn, "TagKeys": ["a"]}),
    )
    .await;
    let tags = call(&s, "ListTagsForResource", json!({"ResourceARN": arn}))
        .await
        .json();
    assert_eq!(tags["Tags"], json!({"b": "2", "c": "3"}));

    let mut p = target();
    p["PolicyName"] = json!("cpu");
    p["PolicyType"] = json!("TargetTrackingScaling");
    p["TargetTrackingScalingPolicyConfiguration"] = json!({"TargetValue": 50.0});
    let put = call(&s, "PutScalingPolicy", p).await.json();
    assert_eq!(put["Alarms"].as_array().unwrap().len(), 2);

    let acts = call(
        &s,
        "DescribeScalingActivities",
        json!({"ServiceNamespace": "ecs"}),
    )
    .await
    .json();
    assert_eq!(acts["ScalingActivities"], json!([]));

    assert_eq!(
        call(&s, "DeregisterScalableTarget", target()).await.status,
        200
    );
    let pols = call(
        &s,
        "DescribeScalingPolicies",
        json!({"ServiceNamespace": "ecs"}),
    )
    .await
    .json();
    assert_eq!(pols["ScalingPolicies"], json!([]));
    let r = call(&s, "DeregisterScalableTarget", target()).await;
    assert_eq!(r.json()["__type"], "ObjectNotFoundException");
}
