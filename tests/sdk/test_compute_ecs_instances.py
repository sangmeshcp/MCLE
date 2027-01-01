# verifies(L2): aws/ecs: RegisterContainerInstance, DeregisterContainerInstance, DescribeContainerInstances, ListContainerInstances, UpdateContainerInstancesState, PutAttributes, DeleteAttributes, ListAttributes, StartTask
# verifies(L2): aws/ecs: CreateTaskSet, UpdateTaskSet, UpdateServicePrimaryTaskSet, DeleteTaskSet, DescribeTaskSets
"""Container instances and task sets over the stand-in container CLI."""
import json

import pytest
from botocore.exceptions import ClientError

from compute_fake import emulator, linux, until
from test_aws_iam_resources import client
from test_compute_ecs import definition

pytestmark = linux


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def refused(call, expected, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    assert e.value.response["Error"]["Code"] == expected


def test_container_instances_and_start_task(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="c")
    made = ecs.register_container_instance(
        cluster="c", instanceIdentityDocument=json.dumps({"instanceId": "i-1"}),
        totalResources=[{"name": "CPU", "type": "INTEGER", "integerValue": 1024}],
        tags=[{"key": "a", "value": "b"}])["containerInstance"]
    arn = made["containerInstanceArn"]
    assert made["status"] == "ACTIVE" and made["ec2InstanceId"] == "i-1"
    assert ecs.list_container_instances(cluster="c")["containerInstanceArns"] == [arn]
    assert ecs.describe_clusters(clusters=["c"])["clusters"][0]["registeredContainerInstancesCount"] == 1
    got = ecs.describe_container_instances(cluster="c", containerInstances=[arn, "nope"], include=["TAGS"])
    assert got["containerInstances"][0]["tags"] == [{"key": "a", "value": "b"}]
    assert got["failures"] == [{"arn": "nope", "reason": "MISSING"}]
    refused(ecs.delete_cluster, "ClusterContainsContainerInstancesException", cluster="c")

    ecs.put_attributes(cluster="c", attributes=[{"name": "stack", "value": "prod", "targetId": arn}])
    listed = ecs.list_attributes(cluster="c", targetType="container-instance", attributeName="stack")
    assert listed["attributes"][0]["value"] == "prod" and listed["attributes"][0]["targetId"] == arn
    ecs.delete_attributes(cluster="c", attributes=[{"name": "stack", "targetId": arn}])
    assert ecs.list_attributes(cluster="c", targetType="container-instance")["attributes"] == []
    refused(ecs.put_attributes, "TargetNotFoundException", cluster="c",
            attributes=[{"name": "x", "targetId": "nope"}])

    definition(ecs, "web", "alpine", command=["sleep", "60"])
    started = ecs.start_task(cluster="c", taskDefinition="web", containerInstances=[arn, "nope"])
    task = started["tasks"][0]
    assert task["containerInstanceArn"] == arn and task["launchType"] == "EC2"
    assert started["failures"] == [{"arn": "nope", "reason": "MISSING"}]
    assert ecs.list_tasks(cluster="c", containerInstance=arn)["taskArns"] == [task["taskArn"]]
    until(lambda: ecs.describe_container_instances(cluster="c", containerInstances=[arn])[
        "containerInstances"][0]["runningTasksCount"] == 1, "the task to be counted")
    drained = ecs.update_container_instances_state(cluster="c", containerInstances=[arn], status="DRAINING")
    assert drained["containerInstances"][0]["status"] == "DRAINING"
    refused_start = ecs.start_task(cluster="c", taskDefinition="web", containerInstances=[arn])
    assert refused_start["failures"][0]["reason"] == "INACTIVE"
    refused(ecs.deregister_container_instance, "InvalidParameterException", cluster="c", containerInstance=arn)
    gone = ecs.deregister_container_instance(cluster="c", containerInstance=arn, force=True)
    assert gone["containerInstance"]["status"] == "INACTIVE"
    ecs.stop_task(cluster="c", task=task["taskArn"])


def test_task_sets(mcle):
    ecs = client(mcle.url, "ecs")
    ecs.create_cluster(clusterName="c")
    definition(ecs, "web", "alpine", command=["sleep", "60"])
    ecs.create_service(cluster="c", serviceName="s", desiredCount=2, deploymentController={"type": "EXTERNAL"})
    made = ecs.create_task_set(cluster="c", service="s", taskDefinition="web",
                               scale={"value": 50, "unit": "PERCENT"}, externalId="blue")["taskSet"]
    assert made["computedDesiredCount"] == 1 and made["status"] == "ACTIVE"

    def running(n):
        return until(lambda: len(ecs.list_tasks(cluster="c", serviceName="s")["taskArns"]) == n,
                     f"{n} tasks")

    running(1)
    ecs.update_task_set(cluster="c", service="s", taskSet=made["id"], scale={"value": 100, "unit": "PERCENT"})
    running(2)
    primary = ecs.update_service_primary_task_set(cluster="c", service="s", primaryTaskSet=made["taskSetArn"])
    assert primary["taskSet"]["status"] == "PRIMARY"
    ecs.update_service(cluster="c", service="s", desiredCount=1)
    running(1)
    service = ecs.describe_services(cluster="c", services=["s"])["services"][0]
    assert service["taskSets"][0]["externalId"] == "blue" and service["desiredCount"] == 1
    sets = ecs.describe_task_sets(cluster="c", service="s", taskSets=[made["id"], "nope"])
    assert len(sets["taskSets"]) == 1 and sets["failures"][0]["reason"] == "MISSING"
    refused(ecs.delete_task_set, "InvalidParameterException", cluster="c", service="s", taskSet=made["id"])
    ecs.delete_task_set(cluster="c", service="s", taskSet=made["id"], force=True)
    running(0)
    refused(ecs.update_task_set, "TaskSetNotFoundException", cluster="c", service="s", taskSet=made["id"],
            scale={"value": 1, "unit": "PERCENT"})
    ecs.delete_service(cluster="c", service="s", force=True)
