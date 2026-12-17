# verifies(L2): aws/rds: ModifyDBCluster, StopDBCluster, StartDBCluster, FailoverDBCluster
# verifies(L2): aws/rds: CreateDBClusterSnapshot, DescribeDBClusterSnapshots, DeleteDBClusterSnapshot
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


def cluster(rds, name="aur"):
    c = rds.create_db_cluster(DBClusterIdentifier=name, Engine="aurora-postgresql", MasterUsername="app",
                              MasterUserPassword="password1")["DBCluster"]
    for i in (1, 2):
        rds.create_db_instance(DBInstanceIdentifier=f"{name}-{i}", DBClusterIdentifier=name,
                               Engine="aurora-postgresql", DBInstanceClass="db.r6g.large")
    return c


def get(rds, name="aur"):
    return rds.describe_db_clusters(DBClusterIdentifier=name)["DBClusters"][0]


def test_modify_stop_start_failover(rds):
    cluster(rds)
    m = rds.modify_db_cluster(DBClusterIdentifier="aur", BackupRetentionPeriod=9, DeletionProtection=True,
                              PreferredBackupWindow="01:00-02:00", ApplyImmediately=True)["DBCluster"]
    assert m["DBClusterIdentifier"] == "aur"
    got = get(rds)
    assert got["BackupRetentionPeriod"] == 9 and got["DeletionProtection"] is True
    assert got["PreferredBackupWindow"] == "01:00-02:00"
    assert code(rds.modify_db_cluster, DBClusterIdentifier="nope", BackupRetentionPeriod=3) == "DBClusterNotFoundFault"

    before = {m["DBInstanceIdentifier"]: m["IsClusterWriter"] for m in get(rds)["DBClusterMembers"]}
    writer = next(k for k, v in before.items() if v)
    f = rds.failover_db_cluster(DBClusterIdentifier="aur")["DBCluster"]
    assert f["DBClusterIdentifier"] == "aur"
    after = {m["DBInstanceIdentifier"]: m["IsClusterWriter"] for m in get(rds)["DBClusterMembers"]}
    assert sum(after.values()) == 1 and not after[writer]
    assert code(rds.failover_db_cluster, DBClusterIdentifier="nope") == "DBClusterNotFoundFault"

    assert rds.stop_db_cluster(DBClusterIdentifier="aur")["DBCluster"]["DBClusterIdentifier"] == "aur"
    assert get(rds)["Status"] == "stopped"
    assert code(rds.stop_db_cluster, DBClusterIdentifier="aur") == "InvalidDBClusterStateFault"
    rds.start_db_cluster(DBClusterIdentifier="aur")
    assert get(rds)["Status"] == "available"
    assert code(rds.start_db_cluster, DBClusterIdentifier="aur") == "InvalidDBClusterStateFault"


def test_cluster_snapshots(rds):
    cluster(rds)
    s = rds.create_db_cluster_snapshot(DBClusterSnapshotIdentifier="csnap1", DBClusterIdentifier="aur",
                                       Tags=[{"Key": "k", "Value": "v"}])["DBClusterSnapshot"]
    assert s["DBClusterSnapshotIdentifier"] == "csnap1" and s["DBClusterIdentifier"] == "aur"
    assert s["Status"] == "available" and s["SnapshotType"] == "manual" and s["Engine"] == "aurora-postgresql"
    assert s["DBClusterSnapshotArn"].endswith(":cluster-snapshot:csnap1")
    assert code(rds.create_db_cluster_snapshot, DBClusterSnapshotIdentifier="csnap1",
                DBClusterIdentifier="aur") == "DBClusterSnapshotAlreadyExistsFault"
    assert code(rds.create_db_cluster_snapshot, DBClusterSnapshotIdentifier="x",
                DBClusterIdentifier="nope") == "DBClusterNotFoundFault"
    rds.create_db_cluster_snapshot(DBClusterSnapshotIdentifier="csnap2", DBClusterIdentifier="aur")

    listed = rds.describe_db_cluster_snapshots()["DBClusterSnapshots"]
    assert sorted(x["DBClusterSnapshotIdentifier"] for x in listed) == ["csnap1", "csnap2"]
    assert len(rds.describe_db_cluster_snapshots(DBClusterIdentifier="aur")["DBClusterSnapshots"]) == 2
    one = rds.describe_db_cluster_snapshots(DBClusterSnapshotIdentifier="csnap1")["DBClusterSnapshots"]
    assert [x["DBClusterSnapshotIdentifier"] for x in one] == ["csnap1"]
    assert code(rds.describe_db_cluster_snapshots, DBClusterSnapshotIdentifier="nope") == "DBClusterSnapshotNotFoundFault"

    assert rds.delete_db_cluster_snapshot(DBClusterSnapshotIdentifier="csnap1")["DBClusterSnapshot"][
        "DBClusterSnapshotIdentifier"] == "csnap1"
    assert [x["DBClusterSnapshotIdentifier"] for x in rds.describe_db_cluster_snapshots()["DBClusterSnapshots"]] == ["csnap2"]
    assert code(rds.delete_db_cluster_snapshot, DBClusterSnapshotIdentifier="csnap1") == "DBClusterSnapshotNotFoundFault"
