"""Redshift security groups, snapshot copy, logging and credentials."""

from aws_catalogue import client, code

PASSWORD = "Sup3rSecret"


def test_security_groups_copy_logging_and_credentials(mcle):
    # verifies(L2): aws/redshift: CreateClusterSecurityGroup, DescribeClusterSecurityGroups, DeleteClusterSecurityGroup
    # verifies(L2): aws/redshift: AuthorizeClusterSecurityGroupIngress, RevokeClusterSecurityGroupIngress
    # verifies(L2): aws/redshift: CreateSnapshotCopyGrant, DescribeSnapshotCopyGrants, DeleteSnapshotCopyGrant, DescribeDefaultClusterParameters
    # verifies(L1): aws/redshift: EnableSnapshotCopy, DisableSnapshotCopy, ModifySnapshotCopyRetentionPeriod
    # verifies(L1): aws/redshift: EnableLogging, DisableLogging, DescribeLoggingStatus, GetClusterCredentials
    r = client(mcle, "redshift", region="ap-south-1")
    sg = {"ClusterSecurityGroupName": "sg"}
    r.create_cluster_security_group(**sg, Description="d", Tags=[{"Key": "a", "Value": "1"}])
    assert code(r.create_cluster_security_group, **sg, Description="d") == "ClusterSecurityGroupAlreadyExists"
    r.authorize_cluster_security_group_ingress(**sg, CIDRIP="10.0.0.0/16")
    assert code(r.authorize_cluster_security_group_ingress, **sg, CIDRIP="10.0.0.0/16") == "AuthorizationAlreadyExists"
    r.authorize_cluster_security_group_ingress(**sg, EC2SecurityGroupName="web", EC2SecurityGroupOwnerId="1")
    group = r.describe_cluster_security_groups(**sg)["ClusterSecurityGroups"][0]
    assert group["IPRanges"][0]["CIDRIP"] == "10.0.0.0/16"
    assert group["EC2SecurityGroups"][0]["EC2SecurityGroupName"] == "web"
    r.revoke_cluster_security_group_ingress(**sg, CIDRIP="10.0.0.0/16")
    assert code(r.revoke_cluster_security_group_ingress, **sg, CIDRIP="10.0.0.0/16") == "AuthorizationNotFound"
    arn = "arn:aws:redshift:ap-south-1:000000000000:securitygroup:sg"
    assert r.describe_tags(ResourceName=arn)["TaggedResources"][0]["Tag"]["Key"] == "a"
    r.delete_cluster_security_group(**sg)
    assert code(r.describe_cluster_security_groups, **sg) == "ClusterSecurityGroupNotFound"

    r.create_cluster(ClusterIdentifier="c", NodeType="ra3.xlplus", MasterUsername="admin",
                     MasterUserPassword=PASSWORD)
    at = {"ClusterIdentifier": "c"}
    r.create_snapshot_copy_grant(SnapshotCopyGrantName="g")
    assert r.describe_snapshot_copy_grants()["SnapshotCopyGrants"][0]["KmsKeyId"]
    assert code(r.enable_snapshot_copy, **at, DestinationRegion="ap-south-1") == "UnknownSnapshotCopyRegionFault"
    copying = r.enable_snapshot_copy(**at, DestinationRegion="us-east-1", SnapshotCopyGrantName="g")["Cluster"]
    assert copying["ClusterSnapshotCopyStatus"]["RetentionPeriod"] == 7
    assert code(r.enable_snapshot_copy, **at, DestinationRegion="us-east-1") == "SnapshotCopyAlreadyEnabledFault"
    assert code(r.delete_snapshot_copy_grant, SnapshotCopyGrantName="g") == "InvalidSnapshotCopyGrantStateFault"
    kept = r.modify_snapshot_copy_retention_period(**at, RetentionPeriod=3)["Cluster"]
    assert kept["ClusterSnapshotCopyStatus"]["RetentionPeriod"] == 3
    r.disable_snapshot_copy(**at)
    assert code(r.disable_snapshot_copy, **at) == "SnapshotCopyAlreadyDisabledFault"
    r.delete_snapshot_copy_grant(SnapshotCopyGrantName="g")

    assert r.enable_logging(**at, BucketName="logs", S3KeyPrefix="p/")["LoggingEnabled"]
    assert r.describe_logging_status(**at)["BucketName"] == "logs"
    r.disable_logging(**at)
    assert not r.describe_logging_status(**at)["LoggingEnabled"]
    got = r.enable_logging(**at, LogDestinationType="cloudwatch", LogExports=["userlog"])
    assert got["LogExports"] == ["userlog"]

    creds = r.get_cluster_credentials(**at, DbUser="Bob", AutoCreate=True, DbGroups=["g"])
    assert creds["DbUser"] == "IAMA:bob" and creds["DbPassword"]
    assert code(r.get_cluster_credentials, ClusterIdentifier="no", DbUser="b") == "ClusterNotFound"

    defaults = r.describe_default_cluster_parameters(ParameterGroupFamily="redshift-2.0")
    assert "require_ssl" in [p["ParameterName"] for p in defaults["DefaultClusterParameters"]["Parameters"]]
    assert code(r.describe_cluster_snapshots, ClusterExists=True) == "UnsupportedOperation"
