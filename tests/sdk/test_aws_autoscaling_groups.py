# verifies(L2): aws/autoscaling: CreateAutoScalingGroup, DescribeAutoScalingGroups, UpdateAutoScalingGroup, SetDesiredCapacity, DeleteAutoScalingGroup
# verifies(L2): aws/autoscaling: DescribeAutoScalingInstances, SetInstanceProtection, DescribeScalingActivities
# verifies(L2): aws/autoscaling: SuspendProcesses, ResumeProcesses, EnableMetricsCollection, DisableMetricsCollection
# verifies(L2): aws/autoscaling: CreateOrUpdateTags, DescribeTags, DeleteTags
# verifies(L2): aws/autoscaling: DescribeWarmPool, DescribeInstanceRefreshes
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("autoscaling", **kw), boto3.client("ec2", **kw)


@pytest.fixture
def asg(clients):
    return clients[0]


def new_group(clients, **kw):
    asg, ec2 = clients
    lt = ec2.create_launch_template(LaunchTemplateName="lt-" + uuid.uuid4().hex[:8],
                                    LaunchTemplateData={"ImageId": "ami-12345678", "InstanceType": "t3.micro"})["LaunchTemplate"]
    name = "g-" + uuid.uuid4().hex[:8]
    args = dict(AutoScalingGroupName=name, LaunchTemplate={"LaunchTemplateId": lt["LaunchTemplateId"], "Version": "$Latest"},
                MinSize=1, MaxSize=4, DesiredCapacity=2, AvailabilityZones=["us-east-1a", "us-east-1b"])
    args.update(kw)
    asg.create_auto_scaling_group(**args)
    return name, lt


def error(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_group_lifecycle(clients):
    asg, _ = clients
    name, lt = new_group(clients, Tags=[{"Key": "env", "Value": "dev", "PropagateAtLaunch": True}])
    g = asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"][0]
    assert g["AutoScalingGroupName"] == name and g["AutoScalingGroupARN"].startswith("arn:aws:autoscaling:us-east-1:")
    assert (g["MinSize"], g["MaxSize"], g["DesiredCapacity"]) == (1, 4, 2)
    assert g["LaunchTemplate"]["LaunchTemplateName"] == lt["LaunchTemplateName"]
    assert len(g["Instances"]) == 2 and all(i["LifecycleState"] == "InService" for i in g["Instances"])
    assert [t["Key"] for t in g["Tags"]] == ["env"]
    assert error(asg.create_auto_scaling_group, AutoScalingGroupName=name, MinSize=0, MaxSize=1,
                 LaunchTemplate={"LaunchTemplateId": lt["LaunchTemplateId"]}) == "AlreadyExists"
    assert error(asg.describe_warm_pool, AutoScalingGroupName="nope") == "ValidationError"

    asg.update_auto_scaling_group(AutoScalingGroupName=name, MaxSize=6, HealthCheckGracePeriod=60)
    g = asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"][0]
    assert g["MaxSize"] == 6 and g["HealthCheckGracePeriod"] == 60

    asg.set_desired_capacity(AutoScalingGroupName=name, DesiredCapacity=4)
    g = asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"][0]
    assert g["DesiredCapacity"] == 4 and len(g["Instances"]) == 4
    assert error(asg.set_desired_capacity, AutoScalingGroupName=name, DesiredCapacity=9) == "ValidationError"

    ids = [i["InstanceId"] for i in g["Instances"]]
    found = asg.describe_auto_scaling_instances(InstanceIds=ids[:2])["AutoScalingInstances"]
    assert sorted(i["InstanceId"] for i in found) == sorted(ids[:2])
    assert all(i["AutoScalingGroupName"] == name for i in found)
    asg.set_instance_protection(AutoScalingGroupName=name, InstanceIds=ids[:1], ProtectedFromScaleIn=True)
    g = asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"][0]
    assert {i["InstanceId"]: i["ProtectedFromScaleIn"] for i in g["Instances"]}[ids[0]] is True

    acts = asg.describe_scaling_activities(AutoScalingGroupName=name)["Activities"]
    assert len(acts) >= 2 and all(a["AutoScalingGroupName"] == name and a["StatusCode"] == "Successful" for a in acts)
    assert "Launching" in acts[0]["Description"]
    one = asg.describe_scaling_activities(ActivityIds=[acts[-1]["ActivityId"]])["Activities"]
    assert [a["ActivityId"] for a in one] == [acts[-1]["ActivityId"]]

    page = asg.describe_scaling_activities(AutoScalingGroupName=name, MaxRecords=1)
    assert len(page["Activities"]) == 1 and page["NextToken"]
    nxt = asg.describe_scaling_activities(AutoScalingGroupName=name, MaxRecords=1, NextToken=page["NextToken"])
    assert nxt["Activities"][0]["ActivityId"] != page["Activities"][0]["ActivityId"]

    assert error(asg.delete_auto_scaling_group, AutoScalingGroupName=name) == "ResourceInUse"
    asg.delete_auto_scaling_group(AutoScalingGroupName=name, ForceDelete=True)
    assert asg.describe_scaling_activities(AutoScalingGroupName=name)["Activities"] == []
    kept = asg.describe_scaling_activities(AutoScalingGroupName=name, IncludeDeletedGroups=True)["Activities"]
    assert len(kept) == len(acts)
    assert asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"] == []
    assert error(asg.delete_auto_scaling_group, AutoScalingGroupName=name) == "ValidationError"


def test_processes_and_metrics(clients):
    asg, _ = clients
    name, _ = new_group(clients)

    def group():
        return asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"][0]

    asg.suspend_processes(AutoScalingGroupName=name, ScalingProcesses=["Launch", "AZRebalance"])
    assert sorted(p["ProcessName"] for p in group()["SuspendedProcesses"]) == ["AZRebalance", "Launch"]
    asg.resume_processes(AutoScalingGroupName=name, ScalingProcesses=["Launch"])
    assert [p["ProcessName"] for p in group()["SuspendedProcesses"]] == ["AZRebalance"]
    asg.resume_processes(AutoScalingGroupName=name)
    assert group()["SuspendedProcesses"] == []

    asg.enable_metrics_collection(AutoScalingGroupName=name, Granularity="1Minute",
                                  Metrics=["GroupMinSize", "GroupMaxSize"])
    assert sorted(m["Metric"] for m in group()["EnabledMetrics"]) == ["GroupMaxSize", "GroupMinSize"]
    assert {m["Granularity"] for m in group()["EnabledMetrics"]} == {"1Minute"}
    asg.disable_metrics_collection(AutoScalingGroupName=name, Metrics=["GroupMinSize"])
    assert [m["Metric"] for m in group()["EnabledMetrics"]] == ["GroupMaxSize"]
    asg.disable_metrics_collection(AutoScalingGroupName=name)
    assert group()["EnabledMetrics"] == []


def test_tags(clients):
    asg, _ = clients
    name, _ = new_group(clients)
    asg.create_or_update_tags(Tags=[
        {"ResourceId": name, "ResourceType": "auto-scaling-group", "Key": "team", "Value": "a", "PropagateAtLaunch": True},
        {"ResourceId": name, "ResourceType": "auto-scaling-group", "Key": "tier", "Value": "web", "PropagateAtLaunch": False}])
    tags = asg.describe_tags(Filters=[{"Name": "auto-scaling-group", "Values": [name]}])["Tags"]
    assert {t["Key"]: (t["Value"], t["PropagateAtLaunch"]) for t in tags} == {"team": ("a", True), "tier": ("web", False)}
    asg.create_or_update_tags(Tags=[{"ResourceId": name, "ResourceType": "auto-scaling-group", "Key": "team", "Value": "b"}])
    only = asg.describe_tags(Filters=[{"Name": "auto-scaling-group", "Values": [name]}, {"Name": "key", "Values": ["team"]}])["Tags"]
    assert [(t["Key"], t["Value"]) for t in only] == [("team", "b")]
    asg.delete_tags(Tags=[{"ResourceId": name, "ResourceType": "auto-scaling-group", "Key": "tier"}])
    left = asg.describe_tags(Filters=[{"Name": "auto-scaling-group", "Values": [name]}])["Tags"]
    assert [t["Key"] for t in left] == ["team"]


def test_warm_pool_and_instance_refreshes(clients):
    asg, _ = clients
    name, _ = new_group(clients)
    assert asg.describe_warm_pool(AutoScalingGroupName=name)["Instances"] == []
    assert asg.describe_instance_refreshes(AutoScalingGroupName=name)["InstanceRefreshes"] == []
    assert error(asg.describe_instance_refreshes, AutoScalingGroupName="missing-" + name) == "ValidationError"
