# verifies(L2): aws/applicationautoscaling: RegisterScalableTarget, DescribeScalableTargets, DeregisterScalableTarget
# verifies(L2): aws/applicationautoscaling: PutScalingPolicy, DescribeScalingPolicies, DeleteScalingPolicy
# verifies(L2): aws/applicationautoscaling: PutScheduledAction, DescribeScheduledActions, DeleteScheduledAction
# verifies(L2): aws/applicationautoscaling: DescribeScalingActivities
# verifies(L2): aws/applicationautoscaling: TagResource, UntagResource, ListTagsForResource
import datetime

import boto3
import pytest
from botocore.exceptions import ClientError

DIM = "dynamodb:table:ReadCapacityUnits"


@pytest.fixture
def aas(sandbox):
    url, sb = sandbox
    return boto3.client("application-autoscaling", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def register(aas, table="table/t1", **kw):
    return aas.register_scalable_target(ServiceNamespace="dynamodb", ResourceId=table, ScalableDimension=DIM,
                                        MinCapacity=1, MaxCapacity=10, **kw)["ScalableTargetARN"]


def test_scalable_targets(aas):
    arn = register(aas)
    assert ":application-autoscaling:" in arn and ":scalable-target/" in arn
    assert register(aas) == arn
    t = aas.describe_scalable_targets(ServiceNamespace="dynamodb")["ScalableTargets"]
    assert len(t) == 1 and t[0]["ResourceId"] == "table/t1" and t[0]["MinCapacity"] == 1 and t[0]["MaxCapacity"] == 10
    assert t[0]["ScalableTargetARN"] == arn and t[0]["RoleARN"].startswith("arn:aws:iam::")

    aas.register_scalable_target(ServiceNamespace="dynamodb", ResourceId="table/t1", ScalableDimension=DIM, MaxCapacity=20)
    register(aas, "table/t2")
    got = aas.describe_scalable_targets(ServiceNamespace="dynamodb", ResourceIds=["table/t1"])["ScalableTargets"]
    assert [(x["ResourceId"], x["MinCapacity"], x["MaxCapacity"]) for x in got] == [("table/t1", 1, 20)]
    assert len(aas.describe_scalable_targets(ServiceNamespace="dynamodb")["ScalableTargets"]) == 2
    assert aas.describe_scalable_targets(ServiceNamespace="ecs")["ScalableTargets"] == []

    assert code(aas.register_scalable_target, ServiceNamespace="dynamodb", ResourceId="table/new",
                ScalableDimension=DIM) == "ValidationException"
    aas.deregister_scalable_target(ServiceNamespace="dynamodb", ResourceId="table/t2", ScalableDimension=DIM)
    assert [x["ResourceId"] for x in aas.describe_scalable_targets(ServiceNamespace="dynamodb")["ScalableTargets"]] == ["table/t1"]
    assert code(aas.deregister_scalable_target, ServiceNamespace="dynamodb", ResourceId="table/t2",
                ScalableDimension=DIM) == "ObjectNotFoundException"


def test_policies_and_scheduled_actions(aas):
    assert code(aas.put_scaling_policy, PolicyName="p", ServiceNamespace="dynamodb", ResourceId="table/none",
                ScalableDimension=DIM) == "ObjectNotFoundException"
    register(aas)
    tt = aas.put_scaling_policy(
        PolicyName="track", ServiceNamespace="dynamodb", ResourceId="table/t1", ScalableDimension=DIM,
        PolicyType="TargetTrackingScaling",
        TargetTrackingScalingPolicyConfiguration={
            "TargetValue": 70.0,
            "PredefinedMetricSpecification": {"PredefinedMetricType": "DynamoDBReadCapacityUtilization"}})
    assert ":scalingPolicy:" in tt["PolicyARN"] and len(tt["Alarms"]) == 2
    step = aas.put_scaling_policy(
        PolicyName="step", ServiceNamespace="dynamodb", ResourceId="table/t1", ScalableDimension=DIM,
        StepScalingPolicyConfiguration={"AdjustmentType": "ChangeInCapacity",
                                        "StepAdjustments": [{"MetricIntervalLowerBound": 0, "ScalingAdjustment": 1}]})
    assert step["Alarms"] == []
    pols = aas.describe_scaling_policies(ServiceNamespace="dynamodb")["ScalingPolicies"]
    assert {(p["PolicyName"], p["PolicyType"]) for p in pols} == {("track", "TargetTrackingScaling"), ("step", "StepScaling")}
    only = aas.describe_scaling_policies(ServiceNamespace="dynamodb", PolicyNames=["track"])["ScalingPolicies"]
    assert [p["PolicyARN"] for p in only] == [tt["PolicyARN"]]
    assert only[0]["TargetTrackingScalingPolicyConfiguration"]["TargetValue"] == 70.0
    aas.delete_scaling_policy(PolicyName="step", ServiceNamespace="dynamodb", ResourceId="table/t1", ScalableDimension=DIM)
    assert code(aas.delete_scaling_policy, PolicyName="step", ServiceNamespace="dynamodb", ResourceId="table/t1",
                ScalableDimension=DIM) == "ObjectNotFoundException"

    when = datetime.datetime(2030, 1, 1, tzinfo=datetime.timezone.utc)
    aas.put_scheduled_action(ServiceNamespace="dynamodb", ScheduledActionName="night", ResourceId="table/t1",
                             ScalableDimension=DIM, Schedule="cron(0 1 * * ? *)",
                             ScalableTargetAction={"MinCapacity": 1, "MaxCapacity": 2})
    aas.put_scheduled_action(ServiceNamespace="dynamodb", ScheduledActionName="once", ResourceId="table/t1",
                             ScalableDimension=DIM, Schedule=f"at({when:%Y-%m-%dT%H:%M:%S})",
                             ScalableTargetAction={"MinCapacity": 3})
    acts = {a["ScheduledActionName"]: a for a in aas.describe_scheduled_actions(ServiceNamespace="dynamodb")["ScheduledActions"]}
    assert set(acts) == {"night", "once"} and ":scheduledAction:" in acts["night"]["ScheduledActionARN"]
    assert acts["night"]["ScalableTargetAction"] == {"MinCapacity": 1, "MaxCapacity": 2}
    aas.put_scheduled_action(ServiceNamespace="dynamodb", ScheduledActionName="night", ResourceId="table/t1",
                             ScalableDimension=DIM, Schedule="cron(0 2 * * ? *)")
    one = aas.describe_scheduled_actions(ServiceNamespace="dynamodb", ScheduledActionNames=["night"])["ScheduledActions"]
    assert [a["Schedule"] for a in one] == ["cron(0 2 * * ? *)"]
    aas.delete_scheduled_action(ServiceNamespace="dynamodb", ScheduledActionName="once", ResourceId="table/t1",
                                ScalableDimension=DIM)
    assert [a["ScheduledActionName"] for a in aas.describe_scheduled_actions(ServiceNamespace="dynamodb")["ScheduledActions"]] == ["night"]
    assert code(aas.delete_scheduled_action, ServiceNamespace="dynamodb", ScheduledActionName="once",
                ResourceId="table/t1", ScalableDimension=DIM) == "ObjectNotFoundException"

    aas.deregister_scalable_target(ServiceNamespace="dynamodb", ResourceId="table/t1", ScalableDimension=DIM)
    assert aas.describe_scaling_policies(ServiceNamespace="dynamodb")["ScalingPolicies"] == []
    assert aas.describe_scheduled_actions(ServiceNamespace="dynamodb")["ScheduledActions"] == []


def test_activities_and_tags(aas):
    arn = register(aas, Tags={"env": "dev"})
    assert aas.list_tags_for_resource(ResourceARN=arn)["Tags"] == {"env": "dev"}
    aas.tag_resource(ResourceARN=arn, Tags={"team": "a"})
    assert aas.list_tags_for_resource(ResourceARN=arn)["Tags"] == {"env": "dev", "team": "a"}
    aas.untag_resource(ResourceARN=arn, TagKeys=["env"])
    assert aas.list_tags_for_resource(ResourceARN=arn)["Tags"] == {"team": "a"}
    missing = arn + "-missing"
    assert code(aas.list_tags_for_resource, ResourceARN=missing) == "ResourceNotFoundException"
    assert code(aas.tag_resource, ResourceARN=missing, Tags={"a": "b"}) == "ResourceNotFoundException"

    acts = aas.describe_scaling_activities(ServiceNamespace="dynamodb")["ScalingActivities"]
    assert acts == []
    assert aas.describe_scaling_activities(ServiceNamespace="dynamodb", ResourceId="table/t1",
                                           ScalableDimension=DIM)["ScalingActivities"] == []
