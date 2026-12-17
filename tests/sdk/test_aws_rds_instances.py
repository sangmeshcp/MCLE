# verifies(L2): aws/rds: ModifyDBInstance, RebootDBInstance, StopDBInstance, StartDBInstance, CreateDBInstanceReadReplica
# verifies(L2): aws/rds: CreateDBSnapshot, DescribeDBSnapshots, DeleteDBSnapshot
# verifies(L2): aws/rds: AddTagsToResource, ListTagsForResource, RemoveTagsFromResource
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def rds(sandbox):
    url, sb = sandbox
    return boto3.client("rds", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def make(rds, name="db1", **kw):
    return rds.create_db_instance(DBInstanceIdentifier=name, Engine="postgres", DBInstanceClass="db.t3.micro",
                                  MasterUsername="app", MasterUserPassword="password1", AllocatedStorage=20, **kw)["DBInstance"]


def status(rds, name):
    return rds.describe_db_instances(DBInstanceIdentifier=name)["DBInstances"][0]["DBInstanceStatus"]


def test_modify_reboot_stop_start(rds):
    make(rds)
    m = rds.modify_db_instance(DBInstanceIdentifier="db1", AllocatedStorage=50, DBInstanceClass="db.t3.small",
                               BackupRetentionPeriod=7, MultiAZ=True, ApplyImmediately=True)["DBInstance"]
    assert m["DBInstanceIdentifier"] == "db1"
    got = rds.describe_db_instances(DBInstanceIdentifier="db1")["DBInstances"][0]
    assert got["AllocatedStorage"] == 50 and got["DBInstanceClass"] == "db.t3.small"
    assert got["BackupRetentionPeriod"] == 7 and got["MultiAZ"] is True
    assert code(rds.modify_db_instance, DBInstanceIdentifier="nope", AllocatedStorage=30) == "DBInstanceNotFound"

    assert rds.reboot_db_instance(DBInstanceIdentifier="db1")["DBInstance"]["DBInstanceIdentifier"] == "db1"
    assert status(rds, "db1") == "available"
    assert code(rds.reboot_db_instance, DBInstanceIdentifier="nope") == "DBInstanceNotFound"

    rds.stop_db_instance(DBInstanceIdentifier="db1")
    assert status(rds, "db1") == "stopped"
    assert code(rds.stop_db_instance, DBInstanceIdentifier="db1") == "InvalidDBInstanceState"
    rds.start_db_instance(DBInstanceIdentifier="db1")
    assert status(rds, "db1") == "available"
    assert code(rds.start_db_instance, DBInstanceIdentifier="db1") == "InvalidDBInstanceState"


def test_read_replica(rds):
    make(rds, "primary")
    r = rds.create_db_instance_read_replica(DBInstanceIdentifier="replica", SourceDBInstanceIdentifier="primary")["DBInstance"]
    assert r["DBInstanceIdentifier"] == "replica" and r["ReadReplicaSourceDBInstanceIdentifier"] == "primary"
    assert r["Engine"] == "postgres"
    primary = rds.describe_db_instances(DBInstanceIdentifier="primary")["DBInstances"][0]
    assert primary["ReadReplicaDBInstanceIdentifiers"] == ["replica"]
    assert code(rds.create_db_instance_read_replica, DBInstanceIdentifier="r2",
                SourceDBInstanceIdentifier="nope") == "DBInstanceNotFound"


def test_snapshots(rds):
    make(rds)
    s = rds.create_db_snapshot(DBSnapshotIdentifier="snap1", DBInstanceIdentifier="db1",
                               Tags=[{"Key": "k", "Value": "v"}])["DBSnapshot"]
    assert s["DBSnapshotIdentifier"] == "snap1" and s["DBInstanceIdentifier"] == "db1"
    assert s["Status"] == "available" and s["SnapshotType"] == "manual" and s["Engine"] == "postgres"
    assert s["DBSnapshotArn"].endswith(":snapshot:snap1")
    assert code(rds.create_db_snapshot, DBSnapshotIdentifier="snap1", DBInstanceIdentifier="db1") == "DBSnapshotAlreadyExists"
    assert code(rds.create_db_snapshot, DBSnapshotIdentifier="x", DBInstanceIdentifier="nope") == "DBInstanceNotFound"
    rds.create_db_snapshot(DBSnapshotIdentifier="snap2", DBInstanceIdentifier="db1")

    assert sorted(x["DBSnapshotIdentifier"] for x in rds.describe_db_snapshots()["DBSnapshots"]) == ["snap1", "snap2"]
    by_db = rds.describe_db_snapshots(DBInstanceIdentifier="db1")["DBSnapshots"]
    assert len(by_db) == 2
    one = rds.describe_db_snapshots(DBSnapshotIdentifier="snap1")["DBSnapshots"]
    assert [x["DBSnapshotIdentifier"] for x in one] == ["snap1"]
    assert code(rds.describe_db_snapshots, DBSnapshotIdentifier="nope") == "DBSnapshotNotFound"

    assert rds.delete_db_snapshot(DBSnapshotIdentifier="snap1")["DBSnapshot"]["DBSnapshotIdentifier"] == "snap1"
    assert [x["DBSnapshotIdentifier"] for x in rds.describe_db_snapshots()["DBSnapshots"]] == ["snap2"]
    assert code(rds.delete_db_snapshot, DBSnapshotIdentifier="snap1") == "DBSnapshotNotFound"


def test_tags(rds):
    db = make(rds)
    arn = db["DBInstanceArn"]
    assert rds.list_tags_for_resource(ResourceName=arn)["TagList"] == []
    rds.add_tags_to_resource(ResourceName=arn, Tags=[{"Key": "env", "Value": "dev"}, {"Key": "team", "Value": "a"}])
    tags = {t["Key"]: t["Value"] for t in rds.list_tags_for_resource(ResourceName=arn)["TagList"]}
    assert tags == {"env": "dev", "team": "a"}
    rds.add_tags_to_resource(ResourceName=arn, Tags=[{"Key": "env", "Value": "prod"}])
    tags = {t["Key"]: t["Value"] for t in rds.list_tags_for_resource(ResourceName=arn)["TagList"]}
    assert tags == {"env": "prod", "team": "a"}
    rds.remove_tags_from_resource(ResourceName=arn, TagKeys=["team"])
    assert rds.list_tags_for_resource(ResourceName=arn)["TagList"] == [{"Key": "env", "Value": "prod"}]
    assert code(rds.list_tags_for_resource, ResourceName="arn:aws:rds:us-east-1:000000000000:db:nope") == "DBInstanceNotFound"
