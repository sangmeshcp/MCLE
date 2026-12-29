# verifies(L1): aws/redshift: CreateCluster, DescribeClusters, ModifyCluster, ModifyClusterIamRoles, DeleteCluster, RebootCluster, PauseCluster, ResumeCluster, DescribeLoggingStatus
# verifies(L1): aws/redshift: CreateClusterSubnetGroup, DescribeClusterSubnetGroups, ModifyClusterSubnetGroup, DeleteClusterSubnetGroup
# verifies(L1): aws/redshift: CreateClusterParameterGroup, DescribeClusterParameterGroups, DescribeClusterParameters, ModifyClusterParameterGroup, ResetClusterParameterGroup, DeleteClusterParameterGroup
# verifies(L1): aws/redshift: CreateClusterSnapshot, DescribeClusterSnapshots, DeleteClusterSnapshot, RestoreFromClusterSnapshot, CreateTags, DeleteTags, DescribeTags
"""The Amazon Redshift control plane with boto3."""

import threading

from aws_catalogue import client, code, denied, enforce

PASSWORD = "Sup3rSecret"


def create(r, name, **extra):
    return r.create_cluster(ClusterIdentifier=name, NodeType="ra3.xlplus", MasterUsername="admin",
                            MasterUserPassword=PASSWORD, **extra)["Cluster"]


def test_clusters_groups_and_snapshots(mcle):
    r = client(mcle, "redshift")
    group = r.create_cluster_subnet_group(ClusterSubnetGroupName="Subs", Description="d",
                                          SubnetIds=["subnet-1", "subnet-2"])["ClusterSubnetGroup"]
    assert group["ClusterSubnetGroupName"] == "subs" and len(group["Subnets"]) == 2
    r.modify_cluster_subnet_group(ClusterSubnetGroupName="subs", SubnetIds=["subnet-3"])
    r.create_cluster_parameter_group(ParameterGroupName="pg", ParameterGroupFamily="redshift-2.0", Description="p")
    r.modify_cluster_parameter_group(ParameterGroupName="pg", Parameters=[
        {"ParameterName": "require_ssl", "ParameterValue": "false"}])
    changed = r.describe_cluster_parameters(ParameterGroupName="pg", Source="user")["Parameters"]
    assert [(p["ParameterName"], p["ParameterValue"]) for p in changed] == [("require_ssl", "false")]
    assert code(r.modify_cluster_parameter_group, ParameterGroupName="pg", Parameters=[
        {"ParameterName": "nope", "ParameterValue": "1"}]) == "InvalidParameterValue"
    r.reset_cluster_parameter_group(ParameterGroupName="pg", ResetAllParameters=True)
    assert not r.describe_cluster_parameters(ParameterGroupName="pg", Source="user")["Parameters"]

    assert code(create, r=r, name="c1", ManageMasterPassword=True) == "UnsupportedOperation"
    assert code(create, r=r, name="c1", IamRoles=["r"]) == "InvalidParameterValue"
    assert create(r, "c1", ClusterSubnetGroupName="subs", ClusterParameterGroupName="pg",
                  Tags=[{"Key": "a", "Value": "1"}])["ClusterStatus"] == "creating"
    assert code(create, r=r, name="c1") == "ClusterAlreadyExists"
    cluster = r.describe_clusters(ClusterIdentifier="C1")["Clusters"][0]
    assert cluster["ClusterStatus"] == "available" and cluster["Endpoint"]["Port"] == 5439
    assert cluster["Tags"] == [{"Key": "a", "Value": "1"}] and "MasterUserPassword" not in cluster
    assert r.describe_logging_status(ClusterIdentifier="c1")["LoggingEnabled"] is False
    assert code(r.delete_cluster_subnet_group, ClusterSubnetGroupName="subs") \
        == "InvalidClusterSubnetGroupStateFault"
    assert code(r.delete_cluster_parameter_group, ParameterGroupName="pg") == "InvalidClusterParameterGroupState"

    r.modify_cluster(ClusterIdentifier="c1", ClusterType="multi-node", NumberOfNodes=3)
    assert r.describe_clusters()["Clusters"][0]["NumberOfNodes"] == 3
    r.reboot_cluster(ClusterIdentifier="c1")
    assert r.pause_cluster(ClusterIdentifier="c1")["Cluster"]["ClusterStatus"] == "paused"
    assert code(r.modify_cluster, ClusterIdentifier="c1", NumberOfNodes=2) == "InvalidClusterState"
    r.resume_cluster(ClusterIdentifier="c1")

    r.create_cluster_snapshot(SnapshotIdentifier="s1", ClusterIdentifier="c1")
    assert code(r.delete_cluster, ClusterIdentifier="c1") == "InvalidParameterCombination"
    r.delete_cluster(ClusterIdentifier="c1", FinalClusterSnapshotIdentifier="final")
    assert code(r.describe_clusters, ClusterIdentifier="c1") == "ClusterNotFound"
    assert [s["SnapshotIdentifier"] for s in r.describe_cluster_snapshots(ClusterIdentifier="c1")["Snapshots"]] \
        == ["final", "s1"]
    restored = r.restore_from_cluster_snapshot(ClusterIdentifier="c2", SnapshotIdentifier="s1")["Cluster"]
    assert restored["NumberOfNodes"] == 3 and restored["MasterUsername"] == "admin"
    r.delete_cluster_snapshot(SnapshotIdentifier="s1")
    assert code(r.delete_cluster_snapshot, SnapshotIdentifier="s1") == "ClusterSnapshotNotFound"

    arn = "arn:aws:redshift:us-east-1:000000000000:cluster:c2"
    threads = [threading.Thread(target=r.create_tags, kwargs={"ResourceName": arn,
                                "Tags": [{"Key": f"k{i}", "Value": "v"}]}) for i in range(16)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    r.delete_tags(ResourceName=arn, TagKeys=["k0"])
    assert len(r.describe_tags(ResourceName=arn)["TaggedResources"]) == 15
    assert len(r.describe_tags(ResourceType="cluster")["TaggedResources"]) == 15
    assert code(r.describe_tags, ResourceName=arn + "x") == "ResourceNotFoundFault"

    r.delete_cluster(ClusterIdentifier="c2", SkipFinalClusterSnapshot=True)
    r.delete_cluster_subnet_group(ClusterSubnetGroupName="subs")
    r.delete_cluster_parameter_group(ParameterGroupName="pg")
    assert {g["ParameterGroupName"] for g in r.describe_cluster_parameter_groups()["ParameterGroups"]} \
        == {"default.redshift-1.0", "default.redshift-2.0"}
    assert not r.describe_cluster_subnet_groups()["ClusterSubnetGroups"]


def test_cluster_roles(mcle):
    r = client(mcle, "redshift")
    roles = [f"arn:aws:iam::000000000000:role/r{i}" for i in range(3)]
    attached = lambda c: [x["IamRoleArn"] for x in c.get("IamRoles", [])]  # noqa: E731
    made = create(r, "roles", IamRoles=roles[:2], DefaultIamRoleArn=roles[0])
    assert attached(made) == roles[:2] and made["DefaultIamRoleArn"] == roles[0]
    changed = r.modify_cluster_iam_roles(ClusterIdentifier="roles", AddIamRoles=[roles[2]],
                                         RemoveIamRoles=[roles[0]])["Cluster"]
    assert attached(changed) == roles[1:] and "DefaultIamRoleArn" not in changed
    assert code(r.modify_cluster_iam_roles, ClusterIdentifier="roles",
                DefaultIamRoleArn=roles[0]) == "InvalidParameterValue"
    assert attached(r.describe_clusters(ClusterIdentifier="roles")["Clusters"][0]) == roles[1:]
    r.delete_cluster(ClusterIdentifier="roles", SkipFinalClusterSnapshot=True)


def test_redshift_permissions_under_enforce():
    from conftest import start

    for url in start():
        prefix = "arn:aws:redshift:us-east-1:000000000000:"
        (r,) = enforce(url, ["redshift"],
                       {"Effect": "Allow", "Action": "redshift:*", "Resource": prefix + "cluster:team-*"},
                       {"Effect": "Allow", "Action": "iam:PassRole", "Resource": "arn:aws:iam::000000000000:role/ok"})
        ok, other = ("arn:aws:iam::000000000000:role/" + n for n in ("ok", "other"))
        create(r, "team-a", IamRoles=[ok])
        denied(create, r=r, name="team-b", IamRoles=[ok, other])
        denied(r.modify_cluster_iam_roles, ClusterIdentifier="team-a", AddIamRoles=[other])
        r.modify_cluster_iam_roles(ClusterIdentifier="team-a", RemoveIamRoles=[ok])
        denied(create, r=r, name="other")
        denied(r.create_cluster_subnet_group, ClusterSubnetGroupName="s", Description="d", SubnetIds=["subnet-1"])
