#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/autoscaling: CreateOrUpdateTags, DeleteTags, DescribeTags, SetDesiredCapacity, SetInstanceProtection, DescribeAutoScalingInstances
// verifies(L1): aws/autoscaling: AttachLoadBalancerTargetGroups, DetachLoadBalancerTargetGroups, DescribeLoadBalancerTargetGroups, AttachLoadBalancers, DetachLoadBalancers, DescribeLoadBalancers
// verifies(L1): aws/autoscaling: AttachTrafficSources, DetachTrafficSources, DescribeTrafficSources, SuspendProcesses, ResumeProcesses, EnableMetricsCollection, DisableMetricsCollection
// verifies(L1): aws/autoscaling: PutNotificationConfiguration, DeleteNotificationConfiguration, DescribeNotificationConfigurations, DescribeScalingActivities, DescribeInstanceRefreshes, DescribeWarmPool

use mcle_testkit::{TestResponse, TestServer};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/autoscaling/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_autoscaling::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, params: &str) -> String {
    let h = [
        ("authorization", AUTH),
        ("content-type", "application/x-www-form-urlencoded"),
    ];
    let r: TestResponse = s
        .request("POST", "/", &h, format!("Version=2011-01-01&{params}"))
        .await;
    let body = String::from_utf8_lossy(&r.body).into_owned();
    assert_eq!(r.status, 200, "{params}: {body}");
    body
}

fn count(xml: &str, needle: &str) -> usize {
    xml.matches(needle).count()
}

#[tokio::test]
async fn group_capacity_attachments_and_tags() {
    let s = server().await;
    let g = "AutoScalingGroupName=g1";
    call(&s, &format!("Action=CreateAutoScalingGroup&{g}&MinSize=1&MaxSize=4&LaunchConfigurationName=lc\
        &AvailabilityZones.member.1=us-east-1a&Tags.member.1.Key=a&Tags.member.1.Value=1&Tags.member.1.ResourceId=g1")).await;
    let d = call(
        &s,
        "Action=DescribeAutoScalingGroups&AutoScalingGroupNames.member.1=g1",
    )
    .await;
    assert_eq!(count(&d, "<LifecycleState>InService</LifecycleState>"), 1);

    call(
        &s,
        &format!("Action=SetDesiredCapacity&{g}&DesiredCapacity=3"),
    )
    .await;
    let i = call(&s, "Action=DescribeAutoScalingInstances").await;
    assert_eq!(count(&i, "<InstanceId>"), 3);
    let id = i
        .split("<InstanceId>")
        .nth(1)
        .unwrap()
        .split('<')
        .next()
        .unwrap()
        .to_string();
    call(
        &s,
        &format!(
            "Action=SetInstanceProtection&{g}&InstanceIds.member.1={id}&ProtectedFromScaleIn=true"
        ),
    )
    .await;
    let d = call(&s, "Action=DescribeAutoScalingGroups").await;
    assert_eq!(
        count(&d, "<ProtectedFromScaleIn>true</ProtectedFromScaleIn>"),
        1
    );

    call(&s, "Action=CreateOrUpdateTags&Tags.member.1.ResourceId=g1&Tags.member.1.ResourceType=auto-scaling-group&Tags.member.1.Key=b&Tags.member.1.Value=2").await;
    call(&s, "Action=DeleteTags&Tags.member.1.ResourceId=g1&Tags.member.1.ResourceType=auto-scaling-group&Tags.member.1.Key=a").await;
    let t = call(&s, "Action=DescribeTags&Filters.member.1.Name=auto-scaling-group&Filters.member.1.Values.member.1=g1").await;
    assert!(
        t.contains("<Key>b</Key>") && !t.contains("<Key>a</Key>"),
        "{t}"
    );

    call(&s, &format!("Action=AttachLoadBalancerTargetGroups&{g}&TargetGroupARNs.member.1=arn:tg1&TargetGroupARNs.member.2=arn:tg2")).await;
    call(
        &s,
        &format!("Action=DetachLoadBalancerTargetGroups&{g}&TargetGroupARNs.member.1=arn:tg1"),
    )
    .await;
    let tg = call(&s, &format!("Action=DescribeLoadBalancerTargetGroups&{g}")).await;
    assert!(tg.contains("arn:tg2") && !tg.contains("arn:tg1"), "{tg}");
    call(
        &s,
        &format!("Action=AttachLoadBalancers&{g}&LoadBalancerNames.member.1=clb"),
    )
    .await;
    assert!(call(&s, &format!("Action=DescribeLoadBalancers&{g}"))
        .await
        .contains("clb"));
    call(
        &s,
        &format!("Action=DetachLoadBalancers&{g}&LoadBalancerNames.member.1=clb"),
    )
    .await;
    call(&s, &format!("Action=AttachTrafficSources&{g}&TrafficSources.member.1.Identifier=arn:ts&TrafficSources.member.1.Type=elbv2")).await;
    assert!(call(&s, &format!("Action=DescribeTrafficSources&{g}"))
        .await
        .contains("arn:ts"));
    call(&s, &format!("Action=DetachTrafficSources&{g}&TrafficSources.member.1.Identifier=arn:ts&TrafficSources.member.1.Type=elbv2")).await;

    call(
        &s,
        &format!("Action=SuspendProcesses&{g}&ScalingProcesses.member.1=Launch"),
    )
    .await;
    call(
        &s,
        &format!("Action=EnableMetricsCollection&{g}&Granularity=1Minute"),
    )
    .await;
    let d = call(&s, "Action=DescribeAutoScalingGroups").await;
    assert!(d.contains("<ProcessName>Launch</ProcessName>"));
    assert_eq!(count(&d, "<Metric>"), 8);
    call(&s, &format!("Action=ResumeProcesses&{g}")).await;
    call(
        &s,
        &format!("Action=DisableMetricsCollection&{g}&Metrics.member.1=GroupMinSize"),
    )
    .await;
    let d = call(&s, "Action=DescribeAutoScalingGroups").await;
    assert!(!d.contains("<ProcessName>"));
    assert_eq!(count(&d, "<Metric>"), 7);

    call(&s, &format!("Action=PutNotificationConfiguration&{g}&TopicARN=arn:t&NotificationTypes.member.1=autoscaling:EC2_INSTANCE_LAUNCH")).await;
    let n = call(&s, "Action=DescribeNotificationConfigurations").await;
    assert!(n.contains("EC2_INSTANCE_LAUNCH"));
    call(
        &s,
        &format!("Action=DeleteNotificationConfiguration&{g}&TopicARN=arn:t"),
    )
    .await;
    assert!(!call(&s, "Action=DescribeNotificationConfigurations")
        .await
        .contains("arn:t"));

    call(&s, &format!("Action=DescribeScalingActivities&{g}")).await;
    call(&s, &format!("Action=DescribeInstanceRefreshes&{g}")).await;
    call(&s, &format!("Action=DescribeWarmPool&{g}")).await;
}
