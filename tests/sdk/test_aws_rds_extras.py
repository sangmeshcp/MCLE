# verifies(L2): aws/rds: DescribeEvents, DescribeOrderableDBInstanceOptions, RebootDBCluster, PromoteReadReplica
# verifies(L2): aws/rds: CopyDBSnapshot, CopyDBClusterSnapshot, CopyDBParameterGroup, CopyDBClusterParameterGroup
# verifies(L2): aws/rds: RestoreDBInstanceFromDBSnapshot, RestoreDBClusterFromSnapshot
"""RDS events, orderable options, copies, restores, cluster reboot and replica promotion."""
import contextlib
import datetime
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start


@pytest.fixture
def rds(sandbox):
    url, sb = sandbox
    return boto3.client("rds", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def refused(call, *codes):
    with pytest.raises(ClientError) as e:
        call()
    assert e.value.response["Error"]["Code"] in codes, e.value.response["Error"]


def make(rds, name="db1", **kw):
    kw = {"Engine": "postgres", "DBInstanceClass": "db.t3.small", "MasterUsername": "app",
          "MasterUserPassword": "password123", "AllocatedStorage": 30, "DBName": "app", **kw}
    return rds.create_db_instance(DBInstanceIdentifier=name, **kw)["DBInstance"]


def test_snapshot_copies_and_restores(rds):
    make(rds)
    taken = rds.create_db_snapshot(DBInstanceIdentifier="db1", DBSnapshotIdentifier="s1",
                                   Tags=[{"Key": "a", "Value": "1"}])["DBSnapshot"]
    copied = rds.copy_db_snapshot(SourceDBSnapshotIdentifier=taken["DBSnapshotArn"],
                                  TargetDBSnapshotIdentifier="s2", CopyTags=True)["DBSnapshot"]
    assert copied["SourceDBSnapshotIdentifier"] == taken["DBSnapshotArn"] and copied["AllocatedStorage"] == 30
    assert rds.list_tags_for_resource(ResourceName=copied["DBSnapshotArn"])["TagList"] == [{"Key": "a", "Value": "1"}]
    refused(lambda: rds.copy_db_snapshot(SourceDBSnapshotIdentifier="s1", TargetDBSnapshotIdentifier="s2"),
            "DBSnapshotAlreadyExists")
    refused(lambda: rds.copy_db_snapshot(SourceDBSnapshotIdentifier="nope", TargetDBSnapshotIdentifier="s3"),
            "DBSnapshotNotFound")

    rds.delete_db_instance(DBInstanceIdentifier="db1", SkipFinalSnapshot=True)
    back = rds.restore_db_instance_from_db_snapshot(DBInstanceIdentifier="back", DBSnapshotIdentifier="s2")["DBInstance"]
    assert (back["Engine"], back["AllocatedStorage"], back["MasterUsername"], back["DBName"],
            back["DBInstanceClass"]) == ("postgres", 30, "app", "app", "db.t3.small")
    bigger = rds.restore_db_instance_from_db_snapshot(
        DBInstanceIdentifier="big", DBSnapshotIdentifier="s1", DBInstanceClass="db.r5.large")["DBInstance"]
    assert bigger["DBInstanceClass"] == "db.r5.large"
    refused(lambda: rds.restore_db_instance_from_db_snapshot(
        DBInstanceIdentifier="x", DBSnapshotIdentifier="s1", Engine="mysql"), "InvalidParameterCombination")
    refused(lambda: rds.restore_db_instance_from_db_snapshot(
        DBInstanceIdentifier="back", DBSnapshotIdentifier="s1"), "DBInstanceAlreadyExists")


def test_cluster_copy_restore_reboot_and_promote(rds):
    rds.create_db_cluster(DBClusterIdentifier="c1", Engine="aurora-postgresql", MasterUsername="app",
                          MasterUserPassword="password123", DatabaseName="shop")
    taken = rds.create_db_cluster_snapshot(DBClusterIdentifier="c1", DBClusterSnapshotIdentifier="cs1")
    arn = taken["DBClusterSnapshot"]["DBClusterSnapshotArn"]
    copied = rds.copy_db_cluster_snapshot(SourceDBClusterSnapshotIdentifier="cs1",
                                          TargetDBClusterSnapshotIdentifier="cs2")["DBClusterSnapshot"]
    assert copied["SourceDBClusterSnapshotArn"] == arn
    back = rds.restore_db_cluster_from_snapshot(DBClusterIdentifier="c2", SnapshotIdentifier="cs2",
                                                Engine="aurora-postgresql")["DBCluster"]
    assert (back["DatabaseName"], back["MasterUsername"]) == ("shop", "app")

    assert rds.reboot_db_cluster(DBClusterIdentifier="c1")["DBCluster"]["Status"] == "available"
    rds.stop_db_cluster(DBClusterIdentifier="c1")
    refused(lambda: rds.reboot_db_cluster(DBClusterIdentifier="c1"), "InvalidDBClusterStateFault")

    make(rds, "main")
    rds.create_db_instance_read_replica(DBInstanceIdentifier="replica", SourceDBInstanceIdentifier="main")
    alone = rds.promote_read_replica(DBInstanceIdentifier="replica", BackupRetentionPeriod=5)["DBInstance"]
    assert "ReadReplicaSourceDBInstanceIdentifier" not in alone and alone["BackupRetentionPeriod"] == 5
    main = rds.describe_db_instances(DBInstanceIdentifier="main")["DBInstances"][0]
    assert main["ReadReplicaDBInstanceIdentifiers"] == []
    refused(lambda: rds.promote_read_replica(DBInstanceIdentifier="main"), "InvalidDBInstanceState")


def test_parameter_group_copies(rds):
    rds.create_db_parameter_group(DBParameterGroupName="base", DBParameterGroupFamily="postgres16", Description="d")
    rds.modify_db_parameter_group(DBParameterGroupName="base", Parameters=[
        {"ParameterName": "max_connections", "ParameterValue": "200", "ApplyMethod": "pending-reboot"}])
    copied = rds.copy_db_parameter_group(SourceDBParameterGroupIdentifier="base",
                                         TargetDBParameterGroupIdentifier="copy",
                                         TargetDBParameterGroupDescription="c")["DBParameterGroup"]
    assert copied["DBParameterGroupFamily"] == "postgres16" and copied["Description"] == "c"
    params = rds.describe_db_parameters(DBParameterGroupName="copy")["Parameters"]
    assert [(p["ParameterName"], p["ParameterValue"]) for p in params] == [("max_connections", "200")]
    cluster = rds.copy_db_cluster_parameter_group(
        SourceDBClusterParameterGroupIdentifier="default.aurora-mysql8.0",
        TargetDBClusterParameterGroupIdentifier="mine",
        TargetDBClusterParameterGroupDescription="m")["DBClusterParameterGroup"]
    assert cluster["DBParameterGroupFamily"] == "aurora-mysql8.0"
    refused(lambda: rds.copy_db_parameter_group(SourceDBParameterGroupIdentifier="ghost",
                                                TargetDBParameterGroupIdentifier="x",
                                                TargetDBParameterGroupDescription="x"), "DBParameterGroupNotFound")


def test_events_and_orderable_options(rds):
    make(rds)
    rds.reboot_db_instance(DBInstanceIdentifier="db1")
    rds.create_db_snapshot(DBInstanceIdentifier="db1", DBSnapshotIdentifier="s1")
    events = rds.describe_events()["Events"]
    assert [e["Message"] for e in events] == ["DB instance created", "DB instance restarted",
                                             "Manual snapshot created"]
    assert events[0]["SourceArn"].endswith(":db:db1") and isinstance(events[0]["Date"], datetime.datetime)
    mine = rds.describe_events(SourceIdentifier="db1", SourceType="db-instance",
                               EventCategories=["availability"])["Events"]
    assert [e["Message"] for e in mine] == ["DB instance restarted"]
    past = datetime.datetime(2000, 1, 1, tzinfo=datetime.timezone.utc)
    assert rds.describe_events(EndTime=past)["Events"] == []
    refused(lambda: rds.describe_events(SourceIdentifier="db1"), "InvalidParameterValue")

    options = rds.describe_orderable_db_instance_options(Engine="postgres", EngineVersion="16.4",
                                                         DBInstanceClass="db.t3.micro")["OrderableDBInstanceOptions"]
    assert [(o["EngineVersion"], o["DBInstanceClass"], o["StorageType"]) for o in options] == [
        ("16.4", "db.t3.micro", "gp2")]
    assert options[0]["AvailabilityZones"][0]["Name"] == "us-east-1a"
    first = rds.describe_orderable_db_instance_options(Engine="postgres", MaxRecords=20)
    second = rds.describe_orderable_db_instance_options(Engine="postgres", MaxRecords=20, Marker=first["Marker"])
    assert len(first["OrderableDBInstanceOptions"]) == 20
    assert first["OrderableDBInstanceOptions"] != second["OrderableDBInstanceOptions"]
    assert rds.describe_orderable_db_instance_options(Engine="nope")["OrderableDBInstanceOptions"] == []


def test_access():
    with contextlib.contextmanager(start)({"MCLE_IAM": "enforce"}) as url:
        check_access(url)


def check_access(url):
    def client(name, key="test", secret="x"):
        return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                            aws_access_key_id=key, aws_secret_access_key=secret)

    iam = client("iam")
    iam.create_user(UserName="viewer")
    iam.put_user_policy(UserName="viewer", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Resource": "*", "Action": [
            "rds:DescribeEvents", "rds:DescribeOrderableDBInstanceOptions"]}]}))
    key = iam.create_access_key(UserName="viewer")["AccessKey"]
    viewer = client("rds", key["AccessKeyId"], key["SecretAccessKey"])
    make(client("rds"))
    assert viewer.describe_events()["Events"]
    viewer.describe_orderable_db_instance_options(Engine="mysql")
    for call in [
        lambda: viewer.copy_db_snapshot(SourceDBSnapshotIdentifier="a", TargetDBSnapshotIdentifier="b"),
        lambda: viewer.restore_db_instance_from_db_snapshot(DBInstanceIdentifier="b", DBSnapshotIdentifier="a"),
        lambda: viewer.restore_db_cluster_from_snapshot(DBClusterIdentifier="b", SnapshotIdentifier="a",
                                                        Engine="aurora-mysql"),
        lambda: viewer.promote_read_replica(DBInstanceIdentifier="db1"),
        lambda: viewer.reboot_db_cluster(DBClusterIdentifier="c"),
        lambda: viewer.copy_db_parameter_group(SourceDBParameterGroupIdentifier="a",
                                               TargetDBParameterGroupIdentifier="b",
                                               TargetDBParameterGroupDescription="c"),
    ]:
        refused(call, "AccessDenied", "AccessDeniedException")
