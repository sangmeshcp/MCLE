# verifies(L2): aws/autoscaling: PutScalingPolicy, DescribePolicies, DeletePolicy
# verifies(L2): aws/autoscaling: PutScheduledUpdateGroupAction, DescribeScheduledActions, DeleteScheduledAction
# verifies(L2): aws/autoscaling: PutLifecycleHook, DescribeLifecycleHooks, DeleteLifecycleHook
# verifies(L2): aws/autoscaling: PutNotificationConfiguration, DescribeNotificationConfigurations, DeleteNotificationConfiguration
import datetime
import uuid

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def group(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    asg, ec2 = boto3.client("autoscaling", **kw), boto3.client("ec2", **kw)
    lt = ec2.create_launch_template(LaunchTemplateName="lt-" + uuid.uuid4().hex[:8],
                                    LaunchTemplateData={"ImageId": "ami-12345678", "InstanceType": "t3.micro"})["LaunchTemplate"]
    name = "g-" + uuid.uuid4().hex[:8]
    asg.create_auto_scaling_group(AutoScalingGroupName=name, LaunchTemplate={"LaunchTemplateId": lt["LaunchTemplateId"]},
                                  MinSize=0, MaxSize=5, DesiredCapacity=1, AvailabilityZones=["us-east-1a"])
    return asg, name


def error(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def test_scaling_policies(group):
    asg, name = group
    simple = asg.put_scaling_policy(AutoScalingGroupName=name, PolicyName="up", PolicyType="SimpleScaling",
                                    AdjustmentType="ChangeInCapacity", ScalingAdjustment=2, Cooldown=120)
    assert simple["PolicyARN"].startswith("arn:aws:autoscaling:us-east-1:") and simple["PolicyARN"].endswith("policyName/up")
    tracking = asg.put_scaling_policy(AutoScalingGroupName=name, PolicyName="cpu", PolicyType="TargetTrackingScaling",
                                      TargetTrackingConfiguration={"PredefinedMetricSpecification": {"PredefinedMetricType": "ASGAverageCPUUtilization"},
                                                                   "TargetValue": 50.0})
    assert len(tracking["Alarms"]) == 2

    got = {p["PolicyName"]: p for p in asg.describe_policies(AutoScalingGroupName=name)["ScalingPolicies"]}
    assert set(got) == {"up", "cpu"}
    assert got["up"]["ScalingAdjustment"] == 2 and got["up"]["AdjustmentType"] == "ChangeInCapacity"
    assert got["cpu"]["TargetTrackingConfiguration"]["TargetValue"] == 50.0
    assert [p["PolicyName"] for p in asg.describe_policies(AutoScalingGroupName=name, PolicyNames=["cpu"])["ScalingPolicies"]] == ["cpu"]

    again = asg.put_scaling_policy(AutoScalingGroupName=name, PolicyName="up", AdjustmentType="ChangeInCapacity", ScalingAdjustment=3)
    assert again["PolicyARN"] == simple["PolicyARN"]
    assert asg.describe_policies(AutoScalingGroupName=name, PolicyNames=["up"])["ScalingPolicies"][0]["ScalingAdjustment"] == 3

    asg.delete_policy(AutoScalingGroupName=name, PolicyName="up")
    assert [p["PolicyName"] for p in asg.describe_policies(AutoScalingGroupName=name)["ScalingPolicies"]] == ["cpu"]
    assert error(asg.delete_policy, AutoScalingGroupName=name, PolicyName="up") == "ValidationError"
    assert error(asg.put_scaling_policy, AutoScalingGroupName="missing", PolicyName="x", AdjustmentType="ChangeInCapacity",
                 ScalingAdjustment=1) == "ValidationError"


def test_scheduled_actions(group):
    asg, name = group
    start = datetime.datetime(2030, 1, 1, 8, 0, 0, tzinfo=datetime.timezone.utc)
    asg.put_scheduled_update_group_action(AutoScalingGroupName=name, ScheduledActionName="morning", StartTime=start,
                                          Recurrence="0 8 * * *", MinSize=1, MaxSize=3, DesiredCapacity=2)
    asg.put_scheduled_update_group_action(AutoScalingGroupName=name, ScheduledActionName="once", StartTime=start, MaxSize=4)
    acts = {a["ScheduledActionName"]: a for a in asg.describe_scheduled_actions(AutoScalingGroupName=name)["ScheduledUpdateGroupActions"]}
    assert set(acts) == {"morning", "once"}
    m = acts["morning"]
    assert (m["Recurrence"], m["MinSize"], m["MaxSize"], m["DesiredCapacity"]) == ("0 8 * * *", 1, 3, 2)
    assert m["ScheduledActionARN"].endswith("scheduledActionName/morning")
    assert m["StartTime"].year == 2030
    assert [a["ScheduledActionName"] for a in asg.describe_scheduled_actions(
        AutoScalingGroupName=name, ScheduledActionNames=["once"])["ScheduledUpdateGroupActions"]] == ["once"]
    asg.put_scheduled_update_group_action(AutoScalingGroupName=name, ScheduledActionName="once", StartTime=start, MaxSize=5)
    assert asg.describe_scheduled_actions(AutoScalingGroupName=name, ScheduledActionNames=["once"])["ScheduledUpdateGroupActions"][0]["MaxSize"] == 5
    asg.delete_scheduled_action(AutoScalingGroupName=name, ScheduledActionName="morning")
    assert [a["ScheduledActionName"] for a in asg.describe_scheduled_actions(AutoScalingGroupName=name)["ScheduledUpdateGroupActions"]] == ["once"]
    assert error(asg.delete_scheduled_action, AutoScalingGroupName=name, ScheduledActionName="morning") == "ValidationError"


def test_lifecycle_hooks(group):
    asg, name = group
    asg.put_lifecycle_hook(AutoScalingGroupName=name, LifecycleHookName="drain",
                           LifecycleTransition="autoscaling:EC2_INSTANCE_TERMINATING", HeartbeatTimeout=300, DefaultResult="CONTINUE")
    asg.put_lifecycle_hook(AutoScalingGroupName=name, LifecycleHookName="boot", LifecycleTransition="autoscaling:EC2_INSTANCE_LAUNCHING")
    hooks = {h["LifecycleHookName"]: h for h in asg.describe_lifecycle_hooks(AutoScalingGroupName=name)["LifecycleHooks"]}
    assert set(hooks) == {"drain", "boot"}
    assert (hooks["drain"]["HeartbeatTimeout"], hooks["drain"]["DefaultResult"]) == (300, "CONTINUE")
    assert hooks["boot"]["LifecycleTransition"] == "autoscaling:EC2_INSTANCE_LAUNCHING" and hooks["boot"]["HeartbeatTimeout"] == 3600
    asg.put_lifecycle_hook(AutoScalingGroupName=name, LifecycleHookName="boot", HeartbeatTimeout=60)
    boot = asg.describe_lifecycle_hooks(AutoScalingGroupName=name, LifecycleHookNames=["boot"])["LifecycleHooks"][0]
    assert boot["HeartbeatTimeout"] == 60 and boot["LifecycleTransition"] == "autoscaling:EC2_INSTANCE_LAUNCHING"
    asg.delete_lifecycle_hook(AutoScalingGroupName=name, LifecycleHookName="drain")
    assert [h["LifecycleHookName"] for h in asg.describe_lifecycle_hooks(AutoScalingGroupName=name)["LifecycleHooks"]] == ["boot"]
    assert error(asg.delete_lifecycle_hook, AutoScalingGroupName=name, LifecycleHookName="drain") == "ValidationError"
    assert error(asg.put_lifecycle_hook, AutoScalingGroupName="missing", LifecycleHookName="x") == "ValidationError"


def test_notification_configurations(group):
    asg, name = group
    topic = "arn:aws:sns:us-east-1:000000000000:alerts"
    asg.put_notification_configuration(AutoScalingGroupName=name, TopicARN=topic,
                                       NotificationTypes=["autoscaling:EC2_INSTANCE_LAUNCH", "autoscaling:EC2_INSTANCE_TERMINATE"])
    cfgs = asg.describe_notification_configurations(AutoScalingGroupNames=[name])["NotificationConfigurations"]
    assert sorted(c["NotificationType"] for c in cfgs) == ["autoscaling:EC2_INSTANCE_LAUNCH", "autoscaling:EC2_INSTANCE_TERMINATE"]
    assert {c["TopicARN"] for c in cfgs} == {topic} and {c["AutoScalingGroupName"] for c in cfgs} == {name}
    asg.put_notification_configuration(AutoScalingGroupName=name, TopicARN=topic, NotificationTypes=["autoscaling:EC2_INSTANCE_LAUNCH"])
    cfgs = asg.describe_notification_configurations(AutoScalingGroupNames=[name])["NotificationConfigurations"]
    assert [c["NotificationType"] for c in cfgs] == ["autoscaling:EC2_INSTANCE_LAUNCH"]
    asg.delete_notification_configuration(AutoScalingGroupName=name, TopicARN=topic)
    assert asg.describe_notification_configurations(AutoScalingGroupNames=[name])["NotificationConfigurations"] == []
    assert error(asg.put_notification_configuration, AutoScalingGroupName="missing", TopicARN=topic,
                 NotificationTypes=["autoscaling:EC2_INSTANCE_LAUNCH"]) == "ValidationError"
