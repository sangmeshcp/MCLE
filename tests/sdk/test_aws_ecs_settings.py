# verifies(L2): aws/ecs: ListClusters, UpdateCluster, UpdateClusterSettings, PutClusterCapacityProviders
# verifies(L2): aws/ecs: CreateCapacityProvider, DescribeCapacityProviders, UpdateCapacityProvider, DeleteCapacityProvider
# verifies(L2): aws/ecs: ListTaskDefinitionFamilies, DeleteTaskDefinitions, TagResource, UntagResource, ListTagsForResource
"""ECS cluster settings, capacity providers, task definition families and tags."""
import contextlib
import json

import boto3
import pytest
from botocore.exceptions import ClientError

from conftest import start

ASG = "arn:aws:autoscaling:us-east-1:000000000000:autoScalingGroup:uuid:autoScalingGroupName/web"


@pytest.fixture
def ecs(sandbox):
    url, sb = sandbox
    return boto3.client("ecs", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def refused(call, code):
    with pytest.raises(ClientError) as e:
        call()
    assert e.value.response["Error"]["Code"] == code, e.value.response["Error"]


def tags(ecs, arn):
    return {t["key"]: t["value"] for t in ecs.list_tags_for_resource(resourceArn=arn)["tags"]}


def test_cluster_settings_and_capacity_providers(ecs):
    arns = [ecs.create_cluster(clusterName=n)["cluster"]["clusterArn"] for n in ("one", "two", "three")]
    assert sorted(ecs.list_clusters()["clusterArns"]) == sorted(arns)
    first = ecs.list_clusters(maxResults=2)
    rest = ecs.list_clusters(maxResults=2, nextToken=first["nextToken"])
    assert len(first["clusterArns"]) == 2 and len(rest["clusterArns"]) == 1 and "nextToken" not in rest

    changed = ecs.update_cluster_settings(cluster="one", settings=[{"name": "containerInsights", "value": "enabled"}])
    assert changed["cluster"]["settings"] == [{"name": "containerInsights", "value": "enabled"}]
    updated = ecs.update_cluster(cluster="one", serviceConnectDefaults={"namespace": "ns"})["cluster"]
    assert updated["settings"][0]["value"] == "enabled" and updated["clusterName"] == "one"
    refused(lambda: ecs.update_cluster_settings(cluster="one", settings=[{"name": "containerInsights", "value": "no"}]),
            "InvalidParameterException")
    refused(lambda: ecs.update_cluster(cluster="nope"), "ClusterNotFoundException")

    made = ecs.create_capacity_provider(name="web", autoScalingGroupProvider={"autoScalingGroupArn": ASG},
                                        tags=[{"key": "a", "value": "1"}])["capacityProvider"]
    assert made["status"] == "ACTIVE" and made["autoScalingGroupProvider"]["managedDraining"] == "ENABLED"
    refused(lambda: ecs.create_capacity_provider(name="FARGATE_X", autoScalingGroupProvider={
        "autoScalingGroupArn": ASG}), "InvalidParameterException")
    refused(lambda: ecs.create_capacity_provider(name="web", autoScalingGroupProvider={
        "autoScalingGroupArn": ASG}), "ClientException")
    changed = ecs.update_capacity_provider(name="web", autoScalingGroupProvider={
        "managedScaling": {"status": "ENABLED", "targetCapacity": 80}})["capacityProvider"]
    assert changed["updateStatus"] == "UPDATE_COMPLETE"
    assert changed["autoScalingGroupProvider"]["managedScaling"]["targetCapacity"] == 80

    strategy = [{"capacityProvider": "web", "weight": 1}]
    cluster = ecs.put_cluster_capacity_providers(cluster="one", capacityProviders=["web", "FARGATE"],
                                                 defaultCapacityProviderStrategy=strategy)["cluster"]
    assert cluster["capacityProviders"] == ["web", "FARGATE"]
    assert ecs.describe_clusters(clusters=["one"])["clusters"][0]["defaultCapacityProviderStrategy"] == strategy
    refused(lambda: ecs.put_cluster_capacity_providers(
        cluster="one", capacityProviders=["ghost"], defaultCapacityProviderStrategy=[]), "ClientException")
    refused(lambda: ecs.put_cluster_capacity_providers(
        cluster="one", capacityProviders=["FARGATE"], defaultCapacityProviderStrategy=strategy),
        "InvalidParameterException")
    refused(lambda: ecs.delete_capacity_provider(capacityProvider="web"), "ClientException")

    described = ecs.describe_capacity_providers(capacityProviders=["web", "FARGATE", "ghost"], include=["TAGS"])
    assert [p["name"] for p in described["capacityProviders"]] == ["web", "FARGATE"]
    assert described["failures"][0]["reason"] == "MISSING"
    assert {"FARGATE", "FARGATE_SPOT", "web"} <= {p["name"] for p in ecs.describe_capacity_providers()["capacityProviders"]}
    ecs.tag_resource(resourceArn=made["capacityProviderArn"], tags=[{"key": "b", "value": "2"}])
    ecs.untag_resource(resourceArn=made["capacityProviderArn"], tagKeys=["a"])
    assert tags(ecs, made["capacityProviderArn"]) == {"b": "2"}

    ecs.put_cluster_capacity_providers(cluster="one", capacityProviders=[], defaultCapacityProviderStrategy=[])
    assert ecs.delete_capacity_provider(capacityProvider="web")["capacityProvider"]["status"] == "INACTIVE"
    refused(lambda: ecs.delete_capacity_provider(capacityProvider="FARGATE"), "InvalidParameterException")


def test_families_deletion_and_tags(ecs):
    containers = [{"name": "web", "image": "nginx", "memory": 128}]
    for family in ("api", "api", "apex", "batch"):
        definition = ecs.register_task_definition(family=family, containerDefinitions=containers)["taskDefinition"]
    assert ecs.list_task_definition_families()["families"] == ["apex", "api", "batch"]
    assert ecs.list_task_definition_families(familyPrefix="ap")["families"] == ["apex", "api"]
    ecs.deregister_task_definition(taskDefinition="batch:1")
    assert ecs.list_task_definition_families(status="ACTIVE")["families"] == ["apex", "api"]
    assert ecs.list_task_definition_families(status="INACTIVE")["families"] == ["batch"]

    arn = definition["taskDefinitionArn"].replace("batch:1", "api:2")
    ecs.tag_resource(resourceArn=arn, tags=[{"key": "team", "value": "x"}, {"key": "env", "value": "t"}])
    ecs.untag_resource(resourceArn=arn, tagKeys=["env"])
    assert tags(ecs, arn) == {"team": "x"}
    assert ecs.describe_task_definition(taskDefinition="api:2", include=["TAGS"])["tags"] == [
        {"key": "team", "value": "x"}]
    refused(lambda: ecs.tag_resource(resourceArn=arn, tags=[{"key": "aws:x", "value": "1"}]),
            "InvalidParameterException")

    out = ecs.delete_task_definitions(taskDefinitions=["batch:1", "api:1"])
    assert [d["status"] for d in out["taskDefinitions"]] == ["DELETE_IN_PROGRESS"]
    assert [f["arn"] for f in out["failures"]] == ["api:1"]
    assert "batch" not in ecs.list_task_definition_families()["families"]

    cluster = ecs.create_cluster(clusterName="main", tags=[{"key": "env", "value": "t"}])["cluster"]["clusterArn"]
    ecs.untag_resource(resourceArn=cluster, tagKeys=["env"])
    assert tags(ecs, cluster) == {}
    ecs.create_service(cluster="main", serviceName="web", taskDefinition="api:2", desiredCount=0)
    service = ecs.describe_services(cluster="main", services=["web"])["services"][0]["serviceArn"]
    ecs.tag_resource(resourceArn=service, tags=[{"key": "tier", "value": "front"}])
    assert tags(ecs, service) == {"tier": "front"}
    ecs.untag_resource(resourceArn=service, tagKeys=["tier"])
    assert tags(ecs, service) == {}
    refused(lambda: ecs.list_tags_for_resource(resourceArn=service + "-gone"), "ServiceNotFoundException")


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
            "ecs:ListClusters", "ecs:DescribeCapacityProviders", "ecs:ListTaskDefinitionFamilies"]}]}))
    key = iam.create_access_key(UserName="viewer")["AccessKey"]
    viewer = client("ecs", key["AccessKeyId"], key["SecretAccessKey"])
    cluster = client("ecs").create_cluster(clusterName="main")["cluster"]["clusterArn"]
    assert viewer.list_clusters()["clusterArns"] == [cluster]
    viewer.describe_capacity_providers()
    viewer.list_task_definition_families()
    for call in [lambda: viewer.update_cluster_settings(cluster="main", settings=[]),
                 lambda: viewer.create_capacity_provider(name="x", autoScalingGroupProvider={
                     "autoScalingGroupArn": ASG}),
                 lambda: viewer.delete_task_definitions(taskDefinitions=["a:1"]),
                 lambda: viewer.untag_resource(resourceArn=cluster, tagKeys=["a"])]:
        refused(call, "AccessDeniedException")
