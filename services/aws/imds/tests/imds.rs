#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L2): GetIamInfo, GetInstanceId, GetRegion, GetAvailabilityZone, GetIdentityDocument
use mcle_testkit::TestServer;

#[tokio::test]
async fn metadata_paths() {
    let s = TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_imds::facade(host, &*a)], vec![a])
    })
    .await;
    let t = s
        .request(
            "PUT",
            "/latest/api/token",
            &[("x-aws-ec2-metadata-token-ttl-seconds", "60")],
            "",
        )
        .await;
    assert_eq!(t.header("x-aws-ec2-metadata-token-ttl-seconds"), Some("60"));
    assert_eq!(
        s.request(
            "GET",
            "/latest/meta-data/iam/security-credentials/",
            &[],
            ""
        )
        .await
        .text(),
        "mcle-instance-role"
    );
    let c = s
        .request(
            "GET",
            "/latest/meta-data/iam/security-credentials/mcle-instance-role",
            &[],
            "",
        )
        .await
        .json();
    assert_eq!(c["Code"], "Success");
    assert!(c["AccessKeyId"].as_str().unwrap().starts_with("ASIA"));
    assert_eq!(
        s.request(
            "GET",
            "/latest/meta-data/iam/security-credentials/other",
            &[],
            ""
        )
        .await
        .status,
        404
    );
    assert!(s
        .request("GET", "/latest/meta-data/iam/info", &[], "")
        .await
        .json()["InstanceProfileArn"]
        .as_str()
        .unwrap()
        .ends_with("instance-profile/mcle-instance-role"));
    assert_eq!(
        s.request("GET", "/latest/meta-data/instance-id", &[], "")
            .await
            .text(),
        "i-0mcle00000000000"
    );
    assert_eq!(
        s.request("GET", "/latest/meta-data/placement/region", &[], "")
            .await
            .text(),
        "us-east-1"
    );
    assert_eq!(
        s.request(
            "GET",
            "/latest/meta-data/placement/availability-zone",
            &[],
            ""
        )
        .await
        .text(),
        "us-east-1a"
    );
    assert_eq!(
        s.request("GET", "/latest/dynamic/instance-identity/document", &[], "")
            .await
            .json()["accountId"],
        "000000000000"
    );
}
