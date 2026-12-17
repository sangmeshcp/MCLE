# verifies(L2): aws/eks: CreateCluster, DescribeCluster, ListClusters, DeleteCluster
# verifies(L2): aws/eks: UpdateClusterConfig, UpdateClusterVersion, DescribeUpdate, ListUpdates
# verifies(L2): aws/eks: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.exceptions import ClientError

ROLE = "arn:aws:iam::000000000000:role/eks-cluster"


@pytest.fixture
def eks(sandbox):
    url, sb = sandbox
    return boto3.client("eks", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def make(eks, name="c1", **kw):
    return eks.create_cluster(name=name, roleArn=ROLE, resourcesVpcConfig={"subnetIds": ["subnet-1"]}, **kw)["cluster"]


def test_cluster_lifecycle(eks):
    c = make(eks, tags={"env": "t"})
    assert c["name"] == "c1" and c["status"] == "ACTIVE" and c["roleArn"] == ROLE
    assert c["arn"].endswith(":cluster/c1") and c["endpoint"].startswith("https://")
    assert c["resourcesVpcConfig"]["subnetIds"] == ["subnet-1"] and c["tags"] == {"env": "t"}
    assert code(eks.create_cluster, name="c1", roleArn=ROLE, resourcesVpcConfig={"subnetIds": []}) == "ResourceInUseException"
    make(eks, "c2")
    assert sorted(eks.list_clusters()["clusters"]) == ["c1", "c2"]
    assert eks.describe_cluster(name="c1")["cluster"]["version"] == c["version"]
    assert code(eks.describe_cluster, name="nope") == "ResourceNotFoundException"
    assert eks.delete_cluster(name="c2")["cluster"]["status"] == "DELETING"
    assert eks.list_clusters()["clusters"] == ["c1"]
    assert code(eks.describe_cluster, name="c2") == "ResourceNotFoundException"


def test_updates(eks):
    make(eks)
    assert eks.list_updates(name="c1")["updateIds"] == []
    u = eks.update_cluster_config(name="c1", resourcesVpcConfig={"endpointPublicAccess": False,
                                                                  "endpointPrivateAccess": True})["update"]
    assert u["type"] == "EndpointAccessUpdate" and u["status"] == "Successful"
    cfg = eks.describe_cluster(name="c1")["cluster"]["resourcesVpcConfig"]
    assert cfg["endpointPublicAccess"] is False and cfg["endpointPrivateAccess"] is True
    v = eks.update_cluster_version(name="c1", version="1.33")["update"]
    assert v["type"] == "VersionUpdate"
    assert eks.describe_cluster(name="c1")["cluster"]["version"] == "1.33"
    ids = eks.list_updates(name="c1")["updateIds"]
    assert sorted(ids) == sorted([u["id"], v["id"]])
    got = eks.describe_update(name="c1", updateId=v["id"])["update"]
    assert got["id"] == v["id"] and got["type"] == "VersionUpdate"
    assert any(p["type"] == "Version" and p["value"] == "1.33" for p in got["params"])
    assert code(eks.describe_update, name="c1", updateId="missing") == "ResourceNotFoundException"


def test_tags(eks):
    c = make(eks)
    eks.tag_resource(resourceArn=c["arn"], tags={"a": "1", "b": "2"})
    assert eks.list_tags_for_resource(resourceArn=c["arn"])["tags"] == {"a": "1", "b": "2"}
    eks.untag_resource(resourceArn=c["arn"], tagKeys=["a"])
    assert eks.list_tags_for_resource(resourceArn=c["arn"])["tags"] == {"b": "2"}
    assert eks.describe_cluster(name="c1")["cluster"]["tags"] == {"b": "2"}
