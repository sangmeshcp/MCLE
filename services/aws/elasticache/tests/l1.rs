#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/elasticache: ModifyCacheSubnetGroup, ResetCacheParameterGroup, ModifyCacheCluster, ModifyReplicationGroup, IncreaseReplicaCount, DecreaseReplicaCount
// verifies(L1): aws/elasticache: ModifyServerlessCache, AddTagsToResource, RemoveTagsFromResource, DescribeCacheEngineVersions

use mcle_testkit::TestServer;

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/elasticache/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_elasticache::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, params: &str) -> (u16, String) {
    let h = [
        ("authorization", AUTH),
        ("content-type", "application/x-www-form-urlencoded"),
    ];
    let r = s
        .request("POST", "/", &h, format!("Version=2015-02-02&{params}"))
        .await;
    (r.status, String::from_utf8_lossy(&r.body).into_owned())
}

async fn ok(s: &TestServer, params: &str) -> String {
    let (status, body) = call(s, params).await;
    assert_eq!(status, 200, "{params}: {body}");
    body
}

#[tokio::test]
async fn modify_and_resize() {
    let s = server().await;
    ok(&s, "Action=CreateCacheSubnetGroup&CacheSubnetGroupName=sg&CacheSubnetGroupDescription=d&SubnetIds.SubnetIdentifier.1=subnet-1").await;
    let m = ok(&s, "Action=ModifyCacheSubnetGroup&CacheSubnetGroupName=sg&SubnetIds.SubnetIdentifier.1=subnet-2&SubnetIds.SubnetIdentifier.2=subnet-3").await;
    assert!(
        m.contains("<SubnetIdentifier>subnet-3</SubnetIdentifier>"),
        "{m}"
    );
    assert!(m.contains("<Subnet>"), "{m}");

    ok(&s, "Action=CreateCacheParameterGroup&CacheParameterGroupName=pg&CacheParameterGroupFamily=redis7&Description=d").await;
    ok(&s, "Action=ModifyCacheParameterGroup&CacheParameterGroupName=pg&ParameterNameValues.ParameterNameValue.1.ParameterName=timeout&ParameterNameValues.ParameterNameValue.1.ParameterValue=30").await;
    let p = ok(
        &s,
        "Action=DescribeCacheParameters&CacheParameterGroupName=pg&Source=user",
    )
    .await;
    assert!(p.contains("<ParameterValue>30</ParameterValue>"), "{p}");
    ok(
        &s,
        "Action=ResetCacheParameterGroup&CacheParameterGroupName=pg&ResetAllParameters=true",
    )
    .await;
    let p = ok(
        &s,
        "Action=DescribeCacheParameters&CacheParameterGroupName=pg&Source=user",
    )
    .await;
    assert!(!p.contains("timeout"), "{p}");

    let rg = ok(&s, "Action=CreateReplicationGroup&ReplicationGroupId=rg&ReplicationGroupDescription=d&NumCacheClusters=2&CacheNodeType=cache.t3.micro").await;
    assert!(rg.contains("<ClusterId>rg-002</ClusterId>"), "{rg}");
    let arn = rg
        .split("<ARN>")
        .nth(1)
        .unwrap()
        .split('<')
        .next()
        .unwrap()
        .to_string();
    ok(
        &s,
        "Action=IncreaseReplicaCount&ReplicationGroupId=rg&NewReplicaCount=2&ApplyImmediately=true",
    )
    .await;
    let d = ok(&s, "Action=DescribeReplicationGroups&ReplicationGroupId=rg").await;
    assert!(d.contains("rg-003"), "{d}");
    ok(
        &s,
        "Action=DecreaseReplicaCount&ReplicationGroupId=rg&NewReplicaCount=0&ApplyImmediately=true",
    )
    .await;
    let c = ok(&s, "Action=DescribeCacheClusters").await;
    assert_eq!(c.matches("<CacheClusterId>").count(), 1, "{c}");

    ok(&s, "Action=ModifyReplicationGroup&ReplicationGroupId=rg&ReplicationGroupDescription=new&SnapshotRetentionLimit=5&ApplyImmediately=true").await;
    let d = ok(&s, "Action=DescribeReplicationGroups&ReplicationGroupId=rg").await;
    assert!(
        d.contains("<Description>new</Description>")
            && d.contains("<SnapshotRetentionLimit>5</SnapshotRetentionLimit>"),
        "{d}"
    );
    let c = ok(
        &s,
        "Action=ModifyCacheCluster&CacheClusterId=rg-001&SnapshotRetentionLimit=7",
    )
    .await;
    assert!(
        c.contains("<SnapshotRetentionLimit>7</SnapshotRetentionLimit>"),
        "{c}"
    );

    ok(&s, &format!("Action=AddTagsToResource&ResourceName={arn}&Tags.Tag.1.Key=a&Tags.Tag.1.Value=1&Tags.Tag.2.Key=b&Tags.Tag.2.Value=2")).await;
    let t = ok(
        &s,
        &format!("Action=RemoveTagsFromResource&ResourceName={arn}&TagKeys.member.1=a"),
    )
    .await;
    assert!(
        t.contains("<Key>b</Key>") && !t.contains("<Key>a</Key>"),
        "{t}"
    );

    ok(
        &s,
        "Action=CreateServerlessCache&ServerlessCacheName=sc&Engine=redis",
    )
    .await;
    let m = ok(
        &s,
        "Action=ModifyServerlessCache&ServerlessCacheName=sc&Description=changed",
    )
    .await;
    assert!(m.contains("<Description>changed</Description>"), "{m}");

    let v = ok(&s, "Action=DescribeCacheEngineVersions&Engine=valkey").await;
    assert!(
        v.contains("<CacheParameterGroupFamily>valkey8</CacheParameterGroupFamily>"),
        "{v}"
    );

    let (status, body) = call(
        &s,
        "Action=DescribeReplicationGroups&ReplicationGroupId=nope",
    )
    .await;
    assert_eq!(status, 404);
    assert!(body.contains("ReplicationGroupNotFoundFault"));
}

// verifies(L1): aws/elasticache: DescribeUsers
#[tokio::test]
async fn describe_builtin_default_user() {
    let s = server().await;
    for params in [
        "Action=DescribeUsers&UserId=default",
        "Action=DescribeUsers",
    ] {
        let users = ok(&s, params).await;
        for field in [
            "<UserId>default</UserId>",
            "<UserName>default</UserName>",
            "<Status>active</Status>",
            "<Engine>redis</Engine>",
            "<AccessString>on ~* +@all</AccessString>",
            "<Type>no-password</Type>",
            ":user:default</ARN>",
        ] {
            assert!(users.contains(field), "{users}");
        }
    }
    let (status, _) = call(&s, "Action=DescribeUsers&UserId=missing").await;
    assert_eq!(status, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_replication_group_updates_keep_memberships() {
    let s = server().await;
    for group in ["g1", "g2"] {
        ok(
            &s,
            &format!(
                "Action=CreateUserGroup&UserGroupId={group}&Engine=redis&UserIds.member.1=default"
            ),
        )
        .await;
    }
    ok(&s, "Action=CreateReplicationGroup&ReplicationGroupId=rg&ReplicationGroupDescription=initial&CacheNodeType=cache.t3.micro").await;
    tokio::join!(
        ok(&s, "Action=ModifyReplicationGroup&ReplicationGroupId=rg&UserGroupIdsToAdd.member.1=g1"),
        ok(&s, "Action=ModifyReplicationGroup&ReplicationGroupId=rg&UserGroupIdsToAdd.member.1=g2"),
        ok(&s, "Action=ModifyReplicationGroup&ReplicationGroupId=rg&ReplicationGroupDescription=updated"),
        ok(&s, "Action=IncreaseReplicaCount&ReplicationGroupId=rg&NewReplicaCount=1&ApplyImmediately=true"),
    );
    let rg = ok(&s, "Action=DescribeReplicationGroups&ReplicationGroupId=rg").await;
    assert!(rg.contains("<Description>updated</Description>"), "{rg}");
    assert!(rg.contains("<ClusterId>rg-002</ClusterId>"), "{rg}");
    assert!(rg.contains(">g1<") && rg.contains(">g2<"), "{rg}");
}
