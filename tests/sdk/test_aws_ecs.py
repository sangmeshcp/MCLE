# verifies(L2): aws/ecs: CreateCluster, DescribeClusters, DeleteCluster, ListTagsForResource, TagResource
# verifies(L2): aws/ecs: RegisterTaskDefinition, DescribeTaskDefinition, DeregisterTaskDefinition, ListTaskDefinitions
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ecs(sandbox):
    url, sb = sandbox
    return boto3.client("ecs", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def test_clusters(ecs):
    c = ecs.create_cluster(clusterName="main", tags=[{"key": "env", "value": "t"}])["cluster"]
    assert c["clusterName"] == "main" and c["status"] == "ACTIVE" and c["clusterArn"].endswith(":cluster/main")
    ecs.create_cluster(clusterName="other")
    described = ecs.describe_clusters(clusters=["main"])
    assert [x["clusterName"] for x in described["clusters"]] == ["main"]
    assert ecs.describe_clusters(clusters=["missing"])["failures"][0]["reason"] == "MISSING"

    ecs.tag_resource(resourceArn=c["clusterArn"], tags=[{"key": "team", "value": "x"}])
    tags = {t["key"]: t["value"] for t in ecs.list_tags_for_resource(resourceArn=c["clusterArn"])["tags"]}
    assert tags == {"env": "t", "team": "x"}

    assert ecs.delete_cluster(cluster="other")["cluster"]["clusterName"] == "other"
    assert ecs.describe_clusters(clusters=["other"])["failures"]
    with pytest.raises(ClientError) as e:
        ecs.delete_cluster(cluster="other")
    assert e.value.response["Error"]["Code"] == "ClusterNotFoundException"


def test_task_definitions(ecs):
    containers = [{"name": "web", "image": "nginx", "memory": 128}]
    r1 = ecs.register_task_definition(family="app", containerDefinitions=containers)["taskDefinition"]
    r2 = ecs.register_task_definition(family="app", containerDefinitions=containers)["taskDefinition"]
    assert r1["revision"] == 1 and r2["revision"] == 2 and r2["status"] == "ACTIVE"

    assert ecs.describe_task_definition(taskDefinition="app:1")["taskDefinition"]["taskDefinitionArn"] == r1["taskDefinitionArn"]
    assert ecs.describe_task_definition(taskDefinition="app")["taskDefinition"]["revision"] == 2
    assert set(ecs.list_task_definitions(familyPrefix="app")["taskDefinitionArns"]) == {r1["taskDefinitionArn"], r2["taskDefinitionArn"]}

    out = ecs.deregister_task_definition(taskDefinition="app:1")["taskDefinition"]
    assert out["status"] == "INACTIVE"
    assert r1["taskDefinitionArn"] not in ecs.list_task_definitions()["taskDefinitionArns"]
    with pytest.raises(ClientError):
        ecs.describe_task_definition(taskDefinition="nope:1")


def test_task_definition_arn_scope(ecs):
    r = ecs.register_task_definition(family="scoped", containerDefinitions=[{"name": "w", "image": "x", "memory": 64}])["taskDefinition"]
    arn = r["taskDefinitionArn"]
    assert ecs.describe_task_definition(taskDefinition=arn)["taskDefinition"]["revision"] == 1
    for foreign in (arn.replace("us-east-1", "eu-west-1"), arn.replace(arn.split(":")[4], "111111111111")):
        with pytest.raises(ClientError):
            ecs.describe_task_definition(taskDefinition=foreign)
