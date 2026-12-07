#![allow(clippy::unwrap_used, clippy::expect_used)]

// verifies(L1): aws/rds: CreateDBSubnetGroup, DescribeDBSubnetGroups, ModifyDBSubnetGroup, DeleteDBSubnetGroup
// verifies(L1): aws/rds: CreateDBParameterGroup, DescribeDBParameterGroups, ModifyDBParameterGroup, ResetDBParameterGroup, DeleteDBParameterGroup, DescribeDBParameters
// verifies(L1): aws/rds: CreateDBClusterParameterGroup, DescribeDBClusterParameterGroups, ModifyDBClusterParameterGroup, ResetDBClusterParameterGroup, DeleteDBClusterParameterGroup, DescribeDBClusterParameters
// verifies(L1): aws/rds: ModifyDBInstance, RebootDBInstance, StartDBInstance, StopDBInstance, CreateDBInstanceReadReplica
// verifies(L1): aws/rds: ModifyDBCluster, StartDBCluster, StopDBCluster, FailoverDBCluster
// verifies(L1): aws/rds: CreateDBSnapshot, DescribeDBSnapshots, DeleteDBSnapshot, CreateDBClusterSnapshot, DescribeDBClusterSnapshots, DeleteDBClusterSnapshot
// verifies(L1): aws/rds: AddTagsToResource, RemoveTagsFromResource, ListTagsForResource, DescribeDBEngineVersions

use mcle_testkit::TestServer;

const AUTH: &str = "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20260101/us-east-1/rds/aws4_request, SignedHeaders=host, Signature=x";

async fn server() -> TestServer {
    TestServer::start(|host| {
        let a = mcle_cloud_aws::adapter(host);
        (vec![mcle_svc_aws_rds::facade(host, &*a)], vec![a])
    })
    .await
}

async fn call(s: &TestServer, params: &str) -> (u16, String) {
    let h = [
        ("authorization", AUTH),
        ("content-type", "application/x-www-form-urlencoded"),
    ];
    let r = s
        .request("POST", "/", &h, format!("Version=2014-10-31&{params}"))
        .await;
    (r.status, String::from_utf8_lossy(&r.body).into_owned())
}

async fn ok(s: &TestServer, params: &str) -> String {
    let (status, body) = call(s, params).await;
    assert_eq!(status, 200, "{params}: {body}");
    body
}

async fn fails(s: &TestServer, params: &str, code: &str) {
    let (status, body) = call(s, params).await;
    assert!(
        status >= 400 && body.contains(code),
        "{params}: {status} {body}"
    );
}

#[tokio::test]
async fn groups() {
    let s = server().await;
    fails(&s, "Action=CreateDBSubnetGroup&DBSubnetGroupName=one&DBSubnetGroupDescription=d&SubnetIds.SubnetIdentifier.1=subnet-1", "DBSubnetGroupDoesNotCoverEnoughAZs").await;
    ok(&s, "Action=CreateDBSubnetGroup&DBSubnetGroupName=Main&DBSubnetGroupDescription=d&SubnetIds.SubnetIdentifier.1=subnet-1&SubnetIds.SubnetIdentifier.2=subnet-2").await;
    let m = ok(&s, "Action=ModifyDBSubnetGroup&DBSubnetGroupName=main&SubnetIds.SubnetIdentifier.1=subnet-3&SubnetIds.SubnetIdentifier.2=subnet-4").await;
    assert!(
        m.contains("<SubnetIdentifier>subnet-4</SubnetIdentifier>"),
        "{m}"
    );
    assert!(
        m.contains("<DBSubnetGroupName>main</DBSubnetGroupName>"),
        "{m}"
    );
    let d = ok(&s, "Action=DescribeDBSubnetGroups&DBSubnetGroupName=main").await;
    assert!(d.contains("<Subnet>"), "{d}");

    for (kind, field) in [
        ("DBParameterGroup", "DBParameterGroupName"),
        ("DBClusterParameterGroup", "DBClusterParameterGroupName"),
    ] {
        ok(
            &s,
            &format!(
                "Action=Create{kind}&{field}=pg&DBParameterGroupFamily=postgres16&Description=d"
            ),
        )
        .await;
        ok(&s, &format!("Action=Modify{kind}&{field}=pg&Parameters.Parameter.1.ParameterName=work_mem&Parameters.Parameter.1.ParameterValue=64&Parameters.Parameter.1.ApplyMethod=immediate")).await;
        let params = if kind == "DBParameterGroup" {
            "DescribeDBParameters"
        } else {
            "DescribeDBClusterParameters"
        };
        let p = ok(&s, &format!("Action={params}&{field}=pg&Source=user")).await;
        assert!(p.contains("<ParameterValue>64</ParameterValue>"), "{p}");
        ok(
            &s,
            &format!("Action=Reset{kind}&{field}=pg&ResetAllParameters=true"),
        )
        .await;
        let p = ok(&s, &format!("Action={params}&{field}=pg&Source=user")).await;
        assert!(!p.contains("work_mem"), "{p}");
        let d = ok(
            &s,
            &format!("Action=Describe{kind}s&{field}=default.postgres16"),
        )
        .await;
        assert!(d.contains("default.postgres16"), "{d}");
        ok(&s, &format!("Action=Delete{kind}&{field}=pg")).await;
        fails(
            &s,
            &format!("Action=Describe{kind}s&{field}=pg"),
            "DBParameterGroupNotFound",
        )
        .await;
    }

    ok(&s, "Action=CreateDBInstance&DBInstanceIdentifier=db1&Engine=postgres&DBInstanceClass=db.t3.micro&MasterUsername=u&MasterUserPassword=password1&AllocatedStorage=20&DBSubnetGroupName=main").await;
    fails(
        &s,
        "Action=DeleteDBSubnetGroup&DBSubnetGroupName=main",
        "InvalidDBSubnetGroupStateFault",
    )
    .await;
    ok(
        &s,
        "Action=DeleteDBInstance&DBInstanceIdentifier=db1&SkipFinalSnapshot=true",
    )
    .await;
    ok(&s, "Action=DeleteDBSubnetGroup&DBSubnetGroupName=main").await;
}

#[tokio::test]
async fn instances() {
    let s = server().await;
    let c = ok(&s, "Action=CreateDBInstance&DBInstanceIdentifier=App&Engine=mysql&DBInstanceClass=db.t3.micro&MasterUsername=admin&MasterUserPassword=password1&AllocatedStorage=20&DBName=app&Tags.Tag.1.Key=env&Tags.Tag.1.Value=dev").await;
    assert!(
        c.contains("<DBInstanceIdentifier>app</DBInstanceIdentifier>"),
        "{c}"
    );
    assert!(c.contains("<Port>3306</Port>"), "{c}");
    assert!(
        c.contains("<DBParameterGroupName>default.mysql8.0</DBParameterGroupName>"),
        "{c}"
    );
    fails(&s, "Action=CreateDBInstance&DBInstanceIdentifier=app&Engine=mysql&DBInstanceClass=db.t3.micro&MasterUsername=admin&MasterUserPassword=password1", "DBInstanceAlreadyExists").await;

    let m = ok(&s, "Action=ModifyDBInstance&DBInstanceIdentifier=app&AllocatedStorage=50&DeletionProtection=true&ApplyImmediately=true&CloudwatchLogsExportConfiguration.EnableLogTypes.member.1=error").await;
    assert!(m.contains("<AllocatedStorage>50</AllocatedStorage>"), "{m}");
    assert!(
        m.contains("<DeletionProtection>true</DeletionProtection>"),
        "{m}"
    );
    assert!(m.contains("error"), "{m}");
    fails(
        &s,
        "Action=DeleteDBInstance&DBInstanceIdentifier=app&SkipFinalSnapshot=true",
        "InvalidParameterCombination",
    )
    .await;
    ok(
        &s,
        "Action=ModifyDBInstance&DBInstanceIdentifier=app&DeletionProtection=false",
    )
    .await;

    let stop = ok(&s, "Action=StopDBInstance&DBInstanceIdentifier=app").await;
    assert!(
        stop.contains("<DBInstanceStatus>stopped</DBInstanceStatus>"),
        "{stop}"
    );
    fails(
        &s,
        "Action=RebootDBInstance&DBInstanceIdentifier=app",
        "InvalidDBInstanceState",
    )
    .await;
    ok(&s, "Action=StartDBInstance&DBInstanceIdentifier=app").await;
    ok(&s, "Action=RebootDBInstance&DBInstanceIdentifier=app").await;

    let r = ok(&s, "Action=CreateDBInstanceReadReplica&DBInstanceIdentifier=app-ro&SourceDBInstanceIdentifier=app").await;
    assert!(
        r.contains(
            "<ReadReplicaSourceDBInstanceIdentifier>app</ReadReplicaSourceDBInstanceIdentifier>"
        ),
        "{r}"
    );
    let d = ok(&s, "Action=DescribeDBInstances&DBInstanceIdentifier=app").await;
    assert!(
        d.contains("<ReadReplicaDBInstanceIdentifier>app-ro</ReadReplicaDBInstanceIdentifier>"),
        "{d}"
    );

    let arn = "arn:aws:rds:us-east-1:000000000000:db:app";
    ok(
        &s,
        &format!(
            "Action=AddTagsToResource&ResourceName={arn}&Tags.Tag.1.Key=team&Tags.Tag.1.Value=data"
        ),
    )
    .await;
    ok(
        &s,
        &format!("Action=RemoveTagsFromResource&ResourceName={arn}&TagKeys.member.1=env"),
    )
    .await;
    let t = ok(
        &s,
        &format!("Action=ListTagsForResource&ResourceName={arn}"),
    )
    .await;
    assert!(
        t.contains("<Key>team</Key>") && !t.contains("<Key>env</Key>"),
        "{t}"
    );

    fails(
        &s,
        "Action=DeleteDBInstance&DBInstanceIdentifier=app",
        "InvalidParameterCombination",
    )
    .await;
    ok(
        &s,
        "Action=DeleteDBInstance&DBInstanceIdentifier=app&FinalDBSnapshotIdentifier=app-final",
    )
    .await;
    let snaps = ok(&s, "Action=DescribeDBSnapshots&DBInstanceIdentifier=app").await;
    assert!(
        snaps.contains("<DBSnapshotIdentifier>app-final</DBSnapshotIdentifier>"),
        "{snaps}"
    );
    let d = ok(&s, "Action=DescribeDBInstances&DBInstanceIdentifier=app-ro").await;
    assert!(!d.contains("ReadReplicaSourceDBInstanceIdentifier"), "{d}");

    ok(
        &s,
        "Action=CreateDBSnapshot&DBSnapshotIdentifier=manual&DBInstanceIdentifier=app-ro",
    )
    .await;
    ok(&s, "Action=DeleteDBSnapshot&DBSnapshotIdentifier=manual").await;
    fails(
        &s,
        "Action=DescribeDBSnapshots&DBSnapshotIdentifier=manual",
        "DBSnapshotNotFound",
    )
    .await;

    let v = ok(
        &s,
        "Action=DescribeDBEngineVersions&Engine=postgres&EngineVersion=16",
    )
    .await;
    assert!(
        v.contains("<EngineVersion>16.4</EngineVersion>") && v.contains("postgres16"),
        "{v}"
    );
}

#[tokio::test]
async fn clusters() {
    let s = server().await;
    let c = ok(&s, "Action=CreateDBCluster&DBClusterIdentifier=aur&Engine=aurora-postgresql&MasterUsername=u&MasterUserPassword=password1&DatabaseName=app").await;
    assert!(
        c.contains("<Port>5432</Port>") && c.contains(".cluster-ro-"),
        "{c}"
    );
    for i in ["aur-1", "aur-2"] {
        ok(&s, &format!("Action=CreateDBInstance&DBInstanceIdentifier={i}&DBClusterIdentifier=aur&Engine=aurora-postgresql&DBInstanceClass=db.r6g.large")).await;
    }
    let d = ok(&s, "Action=DescribeDBClusters&DBClusterIdentifier=aur").await;
    assert!(d.matches("<DBClusterMember>").count() == 2, "{d}");
    let f = ok(
        &s,
        "Action=FailoverDBCluster&DBClusterIdentifier=aur&TargetDBInstanceIdentifier=aur-2",
    )
    .await;
    let writer = f
        .split("<DBClusterMember>")
        .find(|m| m.contains("<IsClusterWriter>true"))
        .unwrap_or_default();
    assert!(writer.contains("aur-2"), "{f}");
    let i = ok(&s, "Action=DescribeDBInstances&Filters.Filter.1.Name=db-cluster-id&Filters.Filter.1.Values.Value.1=aur").await;
    assert_eq!(i.matches("<DBInstance>").count(), 2, "{i}");

    let m = ok(&s, "Action=ModifyDBCluster&DBClusterIdentifier=aur&BackupRetentionPeriod=7&DeletionProtection=true").await;
    assert!(
        m.contains("<BackupRetentionPeriod>7</BackupRetentionPeriod>"),
        "{m}"
    );
    ok(
        &s,
        "Action=ModifyDBCluster&DBClusterIdentifier=aur&DeletionProtection=false",
    )
    .await;
    ok(&s, "Action=StopDBCluster&DBClusterIdentifier=aur").await;
    fails(
        &s,
        "Action=StopDBCluster&DBClusterIdentifier=aur",
        "InvalidDBClusterStateFault",
    )
    .await;
    ok(&s, "Action=StartDBCluster&DBClusterIdentifier=aur").await;

    ok(
        &s,
        "Action=CreateDBClusterSnapshot&DBClusterSnapshotIdentifier=snap&DBClusterIdentifier=aur",
    )
    .await;
    let snaps = ok(
        &s,
        "Action=DescribeDBClusterSnapshots&DBClusterIdentifier=aur",
    )
    .await;
    assert!(
        snaps.contains("<DBClusterSnapshotIdentifier>snap</DBClusterSnapshotIdentifier>"),
        "{snaps}"
    );
    ok(
        &s,
        "Action=DeleteDBClusterSnapshot&DBClusterSnapshotIdentifier=snap",
    )
    .await;

    fails(
        &s,
        "Action=DeleteDBCluster&DBClusterIdentifier=aur&SkipFinalSnapshot=true",
        "InvalidDBClusterStateFault",
    )
    .await;
    for i in ["aur-1", "aur-2"] {
        ok(
            &s,
            &format!("Action=DeleteDBInstance&DBInstanceIdentifier={i}"),
        )
        .await;
    }
    ok(
        &s,
        "Action=DeleteDBCluster&DBClusterIdentifier=aur&SkipFinalSnapshot=true",
    )
    .await;
    fails(
        &s,
        "Action=DescribeDBClusters&DBClusterIdentifier=aur",
        "DBClusterNotFoundFault",
    )
    .await;
}
