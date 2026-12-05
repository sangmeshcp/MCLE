#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/ec2: CreateLaunchTemplateVersion, ModifyLaunchTemplate, DeleteLaunchTemplateVersions, ModifyVpcEndpoint

use mcle_testkit::{TestResponse, TestServer};

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/ec2/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_ec2::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, params: &str) -> TestResponse {
    let h = [
        ("authorization", AUTH),
        ("content-type", "application/x-www-form-urlencoded"),
    ];
    let body = format!("Version=2016-11-15&{params}");
    s.request("POST", "/", &h, body).await
}

fn text(r: &TestResponse) -> String {
    String::from_utf8_lossy(&r.body).into_owned()
}

#[tokio::test]
async fn launch_template_versions() {
    let s = server().await;
    let r = call(
        &s,
        "Action=CreateLaunchTemplate&LaunchTemplateName=web\
         &LaunchTemplateData.ImageId=ami-1&LaunchTemplateData.InstanceType=t3.micro\
         &LaunchTemplateData.SecurityGroupId.1=sg-1\
         &LaunchTemplateData.BlockDeviceMapping.1.DeviceName=%2Fdev%2Fxvda\
         &LaunchTemplateData.BlockDeviceMapping.1.Ebs.VolumeSize=20",
    )
    .await;
    assert_eq!(r.status, 200, "{}", text(&r));
    let dup = call(&s, "Action=CreateLaunchTemplate&LaunchTemplateName=web").await;
    assert!(text(&dup).contains("AlreadyExistsException"));

    let v2 = call(
        &s,
        "Action=CreateLaunchTemplateVersion&LaunchTemplateName=web&SourceVersion=1\
         &LaunchTemplateData.InstanceType=t3.large",
    )
    .await;
    let v2 = text(&v2);
    assert!(v2.contains("<versionNumber>2</versionNumber>"), "{v2}");
    assert!(v2.contains("<imageId>ami-1</imageId>"), "{v2}");
    assert!(v2.contains("<instanceType>t3.large</instanceType>"), "{v2}");
    assert!(v2.contains("<blockDeviceMappingSet>"), "{v2}");
    assert!(v2.contains("<securityGroupIdSet>"), "{v2}");

    let m = call(
        &s,
        "Action=ModifyLaunchTemplate&LaunchTemplateName=web&SetDefaultVersion=2",
    )
    .await;
    assert!(
        text(&m).contains("<defaultVersionNumber>2</defaultVersionNumber>"),
        "{}",
        text(&m)
    );

    let d = text(
        &call(
            &s,
            "Action=DescribeLaunchTemplateVersions&LaunchTemplateName=web&LaunchTemplateVersion.1=%24Default",
        )
        .await,
    );
    assert!(
        d.contains("<versionNumber>2</versionNumber>")
            && !d.contains("<versionNumber>1</versionNumber>"),
        "{d}"
    );

    let del = text(
        &call(
            &s,
            "Action=DeleteLaunchTemplateVersions&LaunchTemplateName=web&LaunchTemplateVersion.1=1&LaunchTemplateVersion.2=2",
        )
        .await,
    );
    assert!(del.contains("launchTemplateVersionIsDefault"), "{del}");
    let all = text(
        &call(
            &s,
            "Action=DescribeLaunchTemplateVersions&LaunchTemplateName=web",
        )
        .await,
    );
    assert!(!all.contains("<versionNumber>1</versionNumber>"), "{all}");

    let gone = call(
        &s,
        "Action=DescribeLaunchTemplates&LaunchTemplateName.1=nope",
    )
    .await;
    assert!(text(&gone).contains("InvalidLaunchTemplateName.NotFoundException"));
}

#[tokio::test]
async fn vpc_endpoint_modify() {
    let s = server().await;
    let vpc = text(&call(&s, "Action=CreateVpc&CidrBlock=10.0.0.0%2F16").await);
    let vpc_id = vpc
        .split("<vpcId>")
        .nth(1)
        .unwrap()
        .split('<')
        .next()
        .unwrap()
        .to_string();
    let ep = text(
        &call(
            &s,
            &format!("Action=CreateVpcEndpoint&VpcId={vpc_id}&ServiceName=com.amazonaws.us-east-1.s3&RouteTableId.1=rtb-a"),
        )
        .await,
    );
    let id = ep
        .split("<vpcEndpointId>")
        .nth(1)
        .unwrap()
        .split('<')
        .next()
        .unwrap()
        .to_string();
    let m = call(
        &s,
        &format!("Action=ModifyVpcEndpoint&VpcEndpointId={id}&AddRouteTableId.1=rtb-b&RemoveRouteTableId.1=rtb-a&ResetPolicy=true"),
    )
    .await;
    assert!(text(&m).contains("<return>true</return>"), "{}", text(&m));
    let d = text(
        &call(
            &s,
            &format!("Action=DescribeVpcEndpoints&VpcEndpointId.1={id}"),
        )
        .await,
    );
    assert!(d.contains("rtb-b") && !d.contains("rtb-a"), "{d}");
}
