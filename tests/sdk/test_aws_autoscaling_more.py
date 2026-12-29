# verifies(L2): aws/autoscaling: CreateLaunchConfiguration, DescribeLaunchConfigurations, DeleteLaunchConfiguration
# verifies(L2): aws/autoscaling: TerminateInstanceInAutoScalingGroup, AttachInstances, DetachInstances, EnterStandby, ExitStandby, SetInstanceHealth
# verifies(L2): aws/autoscaling: StartInstanceRefresh, DescribeInstanceRefreshes, CancelInstanceRefresh, RollbackInstanceRefresh
# verifies(L2): aws/autoscaling: PutWarmPool, DescribeWarmPool, DeleteWarmPool, ExecutePolicy, CompleteLifecycleAction, RecordLifecycleActionHeartbeat
# verifies(L2): aws/autoscaling: BatchPutScheduledUpdateGroupAction, BatchDeleteScheduledAction, DescribeAccountLimits, DescribeAdjustmentTypes
# verifies(L2): aws/autoscaling: DescribeTerminationPolicyTypes, DescribeScalingProcessTypes, DescribeLifecycleHookTypes, DescribeAutoScalingNotificationTypes
import uuid

from test_aws_cognito import client, error, url  # noqa: F401
from test_aws_iam_resources import user


def test_instances_configurations_and_refresh(mcle):
    asg = client(mcle, "autoscaling")
    name = f"g{uuid.uuid4().hex[:8]}"
    asg.create_launch_configuration(LaunchConfigurationName=name, ImageId="ami-1", InstanceType="t3.micro")
    assert error(asg.create_launch_configuration, LaunchConfigurationName=name, ImageId="ami-1",
                 InstanceType="t3.micro") == "AlreadyExists"
    [config] = asg.describe_launch_configurations(LaunchConfigurationNames=[name])["LaunchConfigurations"]
    assert config["ImageId"] == "ami-1" and config["EbsOptimized"] is False
    asg.create_auto_scaling_group(AutoScalingGroupName=name, LaunchConfigurationName=name, MinSize=1, MaxSize=4,
                                  DesiredCapacity=2, AvailabilityZones=["us-east-1a"])
    assert error(asg.delete_launch_configuration, LaunchConfigurationName=name) == "ResourceInUse"

    def group():
        [g] = asg.describe_auto_scaling_groups(AutoScalingGroupNames=[name])["AutoScalingGroups"]
        return g

    def ids():
        return [i["InstanceId"] for i in group()["Instances"]]

    first = ids()
    asg.terminate_instance_in_auto_scaling_group(InstanceId=first[0], ShouldDecrementDesiredCapacity=False)
    assert first[0] not in ids() and len(ids()) == 2
    asg.terminate_instance_in_auto_scaling_group(InstanceId=ids()[0], ShouldDecrementDesiredCapacity=True)
    assert len(ids()) == 1 and group()["DesiredCapacity"] == 1

    asg.attach_instances(AutoScalingGroupName=name, InstanceIds=["i-0123456789abcdef0"])
    assert group()["DesiredCapacity"] == 2 and "i-0123456789abcdef0" in ids()
    standby = asg.enter_standby(AutoScalingGroupName=name, InstanceIds=["i-0123456789abcdef0"],
                                ShouldDecrementDesiredCapacity=True)
    assert standby["Activities"] and group()["DesiredCapacity"] == 1
    states = {i["InstanceId"]: i["LifecycleState"] for i in group()["Instances"]}
    assert states["i-0123456789abcdef0"] == "Standby"
    asg.exit_standby(AutoScalingGroupName=name, InstanceIds=["i-0123456789abcdef0"])
    asg.detach_instances(AutoScalingGroupName=name, InstanceIds=["i-0123456789abcdef0"],
                         ShouldDecrementDesiredCapacity=True)
    assert group()["DesiredCapacity"] == 1 and "i-0123456789abcdef0" not in ids()
    old = ids()
    asg.set_instance_health(InstanceId=old[0], HealthStatus="Unhealthy")
    assert ids() != old and len(ids()) == 1

    old = ids()
    refresh = asg.start_instance_refresh(AutoScalingGroupName=name)["InstanceRefreshId"]
    [done] = asg.describe_instance_refreshes(AutoScalingGroupName=name)["InstanceRefreshes"]
    assert (done["InstanceRefreshId"], done["Status"]) == (refresh, "Successful") and ids() != old
    assert error(asg.cancel_instance_refresh, AutoScalingGroupName=name) == "ActiveInstanceRefreshNotFound"
    assert error(asg.rollback_instance_refresh, AutoScalingGroupName=name) == "ActiveInstanceRefreshNotFound"

    asg.put_warm_pool(AutoScalingGroupName=name, MinSize=2)
    pool = asg.describe_warm_pool(AutoScalingGroupName=name)
    assert pool["WarmPoolConfiguration"]["MinSize"] == 2
    assert [i["LifecycleState"] for i in pool["Instances"]] == ["Warmed:Stopped"] * 2
    asg.delete_warm_pool(AutoScalingGroupName=name)
    assert asg.describe_warm_pool(AutoScalingGroupName=name)["Instances"] == []

    asg.put_scaling_policy(AutoScalingGroupName=name, PolicyName="up", AdjustmentType="ChangeInCapacity",
                           ScalingAdjustment=2)
    asg.execute_policy(AutoScalingGroupName=name, PolicyName="up")
    assert group()["DesiredCapacity"] == 3 and len(ids()) == 3

    asg.put_lifecycle_hook(AutoScalingGroupName=name, LifecycleHookName="h",
                           LifecycleTransition="autoscaling:EC2_INSTANCE_LAUNCHING")
    for call, extra in [(asg.complete_lifecycle_action, {"LifecycleActionResult": "CONTINUE"}),
                        (asg.record_lifecycle_action_heartbeat, {})]:
        assert error(call, AutoScalingGroupName=name, LifecycleHookName="h", InstanceId=ids()[0],
                     **extra) == "ValidationError"

    made = asg.batch_put_scheduled_update_group_action(AutoScalingGroupName=name, ScheduledUpdateGroupActions=[
        {"ScheduledActionName": "night", "Recurrence": "0 0 * * *", "DesiredCapacity": 1}])
    assert made["FailedScheduledUpdateGroupActions"] == []
    dropped = asg.batch_delete_scheduled_action(AutoScalingGroupName=name, ScheduledActionNames=["night", "no"])
    assert [f["ScheduledActionName"] for f in dropped["FailedScheduledActions"]] == ["no"]

    assert asg.describe_account_limits()["NumberOfLaunchConfigurations"] >= 1
    assert len(asg.describe_adjustment_types()["AdjustmentTypes"]) == 3
    assert "Default" in asg.describe_termination_policy_types()["TerminationPolicyTypes"]
    assert {"ProcessName": "Launch"} in asg.describe_scaling_process_types()["Processes"]
    assert len(asg.describe_lifecycle_hook_types()["LifecycleHookTypes"]) == 2
    assert asg.describe_auto_scaling_notification_types()["AutoScalingNotificationTypes"]
    asg.delete_auto_scaling_group(AutoScalingGroupName=name, ForceDelete=True)
    asg.delete_launch_configuration(LaunchConfigurationName=name)


def test_new_operations_are_authorized(url):
    nobody = client(url, "autoscaling", **user(url, ["s3:ListAllMyBuckets"], ["*"]))
    assert error(nobody.describe_launch_configurations) == "AccessDenied"
    allowed = client(url, "autoscaling", **user(url, ["autoscaling:DescribeLaunchConfigurations"], ["*"]))
    assert "LaunchConfigurations" in allowed.describe_launch_configurations()
