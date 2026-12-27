# verifies(L2): aws/dax: CreateSubnetGroup, DescribeSubnetGroups, UpdateSubnetGroup, DeleteSubnetGroup
# verifies(L2): aws/dax: CreateParameterGroup, DescribeParameterGroups, UpdateParameterGroup, DeleteParameterGroup, DescribeParameters, DescribeDefaultParameters
# verifies(L2): aws/dax: CreateCluster, DescribeClusters, UpdateCluster, DeleteCluster, IncreaseReplicationFactor, DecreaseReplicationFactor, RebootNode
# verifies(L2): aws/dax: TagResource, UntagResource, ListTags, DescribeEvents
import contextlib
import datetime
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start

ROLE = "arn:aws:iam::000000000000:role/dax"


@pytest.fixture
def dax(sandbox):
    url, sb = sandbox
    return boto3.client("dax", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_subnet_groups(dax):
    g = dax.create_subnet_group(SubnetGroupName="sg1", Description="d", SubnetIds=["subnet-a", "subnet-b"])["SubnetGroup"]
    assert g["SubnetGroupName"] == "sg1" and g["Description"] == "d"
    assert [s["SubnetIdentifier"] for s in g["Subnets"]] == ["subnet-a", "subnet-b"]
    assert code(dax.create_subnet_group, SubnetGroupName="sg1", SubnetIds=["subnet-a"]) == "SubnetGroupAlreadyExistsFault"
    assert code(dax.create_subnet_group, SubnetGroupName="empty", SubnetIds=[]) == "InvalidParameterValueException"
    up = dax.update_subnet_group(SubnetGroupName="sg1", Description="d2", SubnetIds=["subnet-c"])["SubnetGroup"]
    assert up["Description"] == "d2" and [s["SubnetIdentifier"] for s in up["Subnets"]] == ["subnet-c"]
    assert [x["SubnetGroupName"] for x in dax.describe_subnet_groups(SubnetGroupNames=["sg1"])["SubnetGroups"]] == ["sg1"]
    assert "sg1" in [x["SubnetGroupName"] for x in dax.describe_subnet_groups()["SubnetGroups"]]
    assert code(dax.describe_subnet_groups, SubnetGroupNames=["nope"]) == "SubnetGroupNotFoundFault"
    assert code(dax.update_subnet_group, SubnetGroupName="nope", SubnetIds=["subnet-a"]) == "SubnetGroupNotFoundFault"
    dax.delete_subnet_group(SubnetGroupName="sg1")
    assert code(dax.delete_subnet_group, SubnetGroupName="sg1") == "SubnetGroupNotFoundFault"


def test_parameter_groups(dax):
    defaults = {p["ParameterName"]: p for p in dax.describe_default_parameters()["Parameters"]}
    assert defaults["query-ttl-millis"]["ParameterValue"] == "300000" and "record-ttl-millis" in defaults
    pg = dax.create_parameter_group(ParameterGroupName="pg1", Description="d")["ParameterGroup"]
    assert pg["ParameterGroupName"] == "pg1" and pg["Description"] == "d"
    assert code(dax.create_parameter_group, ParameterGroupName="pg1") == "ParameterGroupAlreadyExistsFault"
    dax.update_parameter_group(ParameterGroupName="pg1",
                               ParameterNameValues=[{"ParameterName": "query-ttl-millis", "ParameterValue": "1000"}])
    vals = {p["ParameterName"]: p["ParameterValue"] for p in dax.describe_parameters(ParameterGroupName="pg1")["Parameters"]}
    assert vals["query-ttl-millis"] == "1000" and vals["record-ttl-millis"] == "300000"
    assert code(dax.update_parameter_group, ParameterGroupName="pg1",
                ParameterNameValues=[{"ParameterName": "bogus", "ParameterValue": "1"}]) == "InvalidParameterValueException"
    assert code(dax.describe_parameters, ParameterGroupName="nope") == "ParameterGroupNotFoundFault"
    names = [g["ParameterGroupName"] for g in dax.describe_parameter_groups()["ParameterGroups"]]
    assert "pg1" in names and "default.dax1.0" in names
    assert [g["ParameterGroupName"] for g in dax.describe_parameter_groups(ParameterGroupNames=["pg1"])["ParameterGroups"]] == ["pg1"]
    dax.delete_parameter_group(ParameterGroupName="pg1")
    assert code(dax.describe_parameter_groups, ParameterGroupNames=["pg1"]) == "ParameterGroupNotFoundFault"
    assert code(dax.delete_parameter_group, ParameterGroupName="pg1") == "ParameterGroupNotFoundFault"


def test_cluster_lifecycle(dax):
    assert code(dax.create_cluster, ClusterName="c0", NodeType="dax.t3.small", ReplicationFactor=11,
                IamRoleArn=ROLE) == "InvalidParameterValueException"
    dax.create_subnet_group(SubnetGroupName="cs", SubnetIds=["subnet-a"])
    dax.create_parameter_group(ParameterGroupName="cp")
    c = dax.create_cluster(ClusterName="c1", NodeType="dax.t3.small", ReplicationFactor=2, IamRoleArn=ROLE,
                           Description="cache", SubnetGroupName="cs", ParameterGroupName="cp",
                           Tags=[{"Key": "env", "Value": "dev"}])["Cluster"]
    assert c["ClusterName"] == "c1" and c["Status"] == "available" and c["TotalNodes"] == 2 and len(c["Nodes"]) == 2
    assert c["ClusterArn"].endswith(":cache/c1") and c["SubnetGroup"] == "cs"
    assert c["ParameterGroup"]["ParameterGroupName"] == "cp" and c["ClusterDiscoveryEndpoint"]["Port"]
    assert code(dax.create_cluster, ClusterName="c1", NodeType="dax.t3.small", ReplicationFactor=1,
                IamRoleArn=ROLE) == "ClusterAlreadyExistsFault"
    assert code(dax.delete_subnet_group, SubnetGroupName="cs") == "SubnetGroupInUseFault"
    assert code(dax.delete_parameter_group, ParameterGroupName="cp") == "InvalidParameterGroupStateFault"

    assert [x["ClusterName"] for x in dax.describe_clusters(ClusterNames=["c1"])["Clusters"]] == ["c1"]
    assert code(dax.describe_clusters, ClusterNames=["nope"]) == "ClusterNotFoundFault"
    up = dax.update_cluster(ClusterName="c1", Description="cache2", PreferredMaintenanceWindow="mon:03:00-mon:04:00")["Cluster"]
    assert up["Description"] == "cache2" and up["PreferredMaintenanceWindow"] == "mon:03:00-mon:04:00"

    more = dax.increase_replication_factor(ClusterName="c1", NewReplicationFactor=4)["Cluster"]
    assert more["TotalNodes"] == 4 and len(more["Nodes"]) == 4
    assert code(dax.increase_replication_factor, ClusterName="c1", NewReplicationFactor=3) == "InvalidParameterValueException"
    less = dax.decrease_replication_factor(ClusterName="c1", NewReplicationFactor=1)["Cluster"]
    assert less["TotalNodes"] == 1 and len(less["Nodes"]) == 1
    assert code(dax.decrease_replication_factor, ClusterName="c1", NewReplicationFactor=2) == "InvalidParameterValueException"

    node = less["Nodes"][0]["NodeId"]
    assert dax.reboot_node(ClusterName="c1", NodeId=node)["Cluster"]["ClusterName"] == "c1"
    assert code(dax.reboot_node, ClusterName="c1", NodeId="missing") == "NodeNotFoundFault"
    assert code(dax.update_cluster, ClusterName="nope", Description="x") == "ClusterNotFoundFault"

    assert dax.delete_cluster(ClusterName="c1")["Cluster"]["Status"] == "deleting"
    assert code(dax.describe_clusters, ClusterNames=["c1"]) == "ClusterNotFoundFault"
    dax.delete_subnet_group(SubnetGroupName="cs")
    dax.delete_parameter_group(ParameterGroupName="cp")


def test_tags(dax):
    c = dax.create_cluster(ClusterName="c2", NodeType="dax.t3.small", ReplicationFactor=1, IamRoleArn=ROLE,
                           Tags=[{"Key": "env", "Value": "dev"}])["Cluster"]
    arn = c["ClusterArn"]
    assert dax.list_tags(ResourceName=arn)["Tags"] == [{"Key": "env", "Value": "dev"}]
    dax.tag_resource(ResourceName=arn, Tags=[{"Key": "team", "Value": "a"}])
    assert {t["Key"]: t["Value"] for t in dax.list_tags(ResourceName=arn)["Tags"]} == {"env": "dev", "team": "a"}
    dax.untag_resource(ResourceName=arn, TagKeys=["env"])
    assert dax.list_tags(ResourceName=arn)["Tags"] == [{"Key": "team", "Value": "a"}]
    assert code(dax.list_tags, ResourceName=arn + "-missing") == "ClusterNotFoundFault"
    assert code(dax.list_tags, ResourceName="not-an-arn") == "InvalidARNFault"


def test_events(dax):
    dax.create_parameter_group(ParameterGroupName="pg1")
    dax.update_parameter_group(ParameterGroupName="pg1", ParameterNameValues=[
        {"ParameterName": "query-ttl-millis", "ParameterValue": "1000"}])
    # Events of one second stay in order.
    events = dax.describe_events()["Events"]
    assert [(e["SourceName"], e["SourceType"], e["Message"]) for e in events] == [
        ("pg1", "PARAMETER_GROUP", "Parameter group created."),
        ("pg1", "PARAMETER_GROUP", "Parameter group updated.")]
    assert isinstance(events[0]["Date"], datetime.datetime)
    assert dax.describe_events(SourceType="CLUSTER")["Events"] == []
    past = datetime.datetime(2000, 1, 1, tzinfo=datetime.timezone.utc)
    assert dax.describe_events(EndTime=past)["Events"] == []
    assert code(dax.describe_events, SourceName="pg1") == "InvalidParameterValueException"


def test_events_access():
    with contextlib.contextmanager(start)({"MCLE_IAM": "enforce"}) as url:
        def client(name, key="test", secret="x"):
            return boto3.client(name, endpoint_url=url, region_name="us-east-1",
                                aws_access_key_id=key, aws_secret_access_key=secret)

        iam = client("iam")
        keys = {}
        for user, action in (("reader", "dax:DescribeEvents"), ("other", "dax:DescribeClusters")):
            iam.create_user(UserName=user)
            iam.put_user_policy(UserName=user, PolicyName="p", PolicyDocument=json.dumps({
                "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": action, "Resource": "*"}]}))
            key = iam.create_access_key(UserName=user)["AccessKey"]
            keys[user] = client("dax", key["AccessKeyId"], key["SecretAccessKey"])
        assert keys["reader"].describe_events()["Events"] == []
        assert code(keys["other"].describe_events) in ("AccessDeniedException", "AccessDenied")
