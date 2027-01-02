# verifies(L2): aws/cloudwatch: DeleteAlarms, DescribeAlarmsForMetric, EnableAlarmActions, DisableAlarmActions
# verifies(L2): aws/cloudwatch: TagResource, UntagResource, ListTagsForResource
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def cw(sandbox):
    url, sb = sandbox
    return boto3.client("cloudwatch", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kw):
    with pytest.raises(ClientError) as e:
        call(**kw)
    return e.value.response["Error"]["Code"]


def alarm(cw, name, metric="CPUUtilization", ns="AWS/EC2", dims=None, period=60, **extra):
    cw.put_metric_alarm(AlarmName=name, MetricName=metric, Namespace=ns, Statistic="Average", Period=period,
                        EvaluationPeriods=1, Threshold=50, ComparisonOperator="GreaterThanThreshold",
                        Dimensions=dims or [], **extra)


def arn(name):
    return f"arn:aws:cloudwatch:us-east-1:000000000000:alarm:{name}"


def get(cw, name):
    return cw.describe_alarms(AlarmNames=[name])["MetricAlarms"][0]


def test_alarm_actions_toggle(cw):
    alarm(cw, "a1", ActionsEnabled=True, AlarmActions=["arn:aws:sns:us-east-1:000000000000:t"])
    alarm(cw, "a2")
    assert get(cw, "a1")["ActionsEnabled"] is True

    cw.disable_alarm_actions(AlarmNames=["a1", "a2", "missing"])
    assert get(cw, "a1")["ActionsEnabled"] is False and get(cw, "a2")["ActionsEnabled"] is False
    assert get(cw, "a1")["AlarmActions"] == ["arn:aws:sns:us-east-1:000000000000:t"]

    cw.enable_alarm_actions(AlarmNames=["a2"])
    assert get(cw, "a2")["ActionsEnabled"] is True and get(cw, "a1")["ActionsEnabled"] is False


def test_describe_alarms_for_metric(cw):
    alarm(cw, "cpu-i1", dims=[{"Name": "InstanceId", "Value": "i-1"}])
    alarm(cw, "cpu-i2", dims=[{"Name": "InstanceId", "Value": "i-2"}])
    alarm(cw, "cpu-any", period=300)
    alarm(cw, "mem", metric="Mem", ns="Custom")

    names = lambda out: sorted(a["AlarmName"] for a in out["MetricAlarms"])
    assert names(cw.describe_alarms_for_metric(MetricName="CPUUtilization", Namespace="AWS/EC2")) == ["cpu-any"]
    assert names(cw.describe_alarms_for_metric(MetricName="CPUUtilization", Namespace="AWS/EC2",
                                               Dimensions=[{"Name": "InstanceId", "Value": "i-2"}])) == ["cpu-i2"]
    assert names(cw.describe_alarms_for_metric(MetricName="CPUUtilization", Namespace="AWS/EC2", Period=300)) == ["cpu-any"]
    assert names(cw.describe_alarms_for_metric(MetricName="Mem", Namespace="Custom")) == ["mem"]
    assert names(cw.describe_alarms_for_metric(MetricName="Mem", Namespace="AWS/EC2")) == []


def test_delete_alarms(cw):
    for n in ("d1", "d2", "d3"):
        alarm(cw, n)
    cw.delete_alarms(AlarmNames=["d1", "d2", "never-existed"])
    assert [a["AlarmName"] for a in cw.describe_alarms()["MetricAlarms"]] == ["d3"]
    cw.delete_alarms(AlarmNames=["d3"])
    assert cw.describe_alarms()["MetricAlarms"] == []
    assert code(cw.list_tags_for_resource, ResourceARN=arn("d3")) == "ResourceNotFound"


def test_alarm_tags(cw):
    alarm(cw, "t1", Tags=[{"Key": "env", "Value": "dev"}])
    assert cw.list_tags_for_resource(ResourceARN=arn("t1"))["Tags"] == [{"Key": "env", "Value": "dev"}]

    cw.tag_resource(ResourceARN=arn("t1"), Tags=[{"Key": "team", "Value": "a"}, {"Key": "env", "Value": "prod"}])
    tags = {t["Key"]: t["Value"] for t in cw.list_tags_for_resource(ResourceARN=arn("t1"))["Tags"]}
    assert tags == {"env": "prod", "team": "a"}

    cw.untag_resource(ResourceARN=arn("t1"), TagKeys=["env", "absent"])
    assert cw.list_tags_for_resource(ResourceARN=arn("t1"))["Tags"] == [{"Key": "team", "Value": "a"}]

    assert code(cw.tag_resource, ResourceARN=arn("nope"), Tags=[{"Key": "a", "Value": "b"}]) == "ResourceNotFound"
    assert code(cw.untag_resource, ResourceARN=arn("nope"), TagKeys=["a"]) == "ResourceNotFound"
    assert code(cw.list_tags_for_resource, ResourceARN=arn("nope")) == "ResourceNotFound"


# verifies(L2): aws/cloudwatch: PutCompositeAlarm
def test_composite_alarm(cw):
    alarm(cw, "cpu")
    alarm(cw, "disk", metric="Disk")
    assert code(cw.put_composite_alarm, AlarmName="c", AlarmRule="ALARM(missing)") == "ValidationError"
    cw.put_composite_alarm(AlarmName="c", AlarmRule='ALARM("cpu") AND NOT OK(disk)',
                           Tags=[{"Key": "a", "Value": "1"}])
    cw.put_composite_alarm(AlarmName="top", AlarmRule=f"ALARM({arn('c')})")

    def state(name):
        return cw.describe_alarms(AlarmNames=[name], AlarmTypes=["CompositeAlarm"])["CompositeAlarms"][0]

    assert state("c")["StateValue"] == "OK" and state("c")["AlarmArn"] == arn("c")
    assert cw.list_tags_for_resource(ResourceARN=arn("c"))["Tags"] == [{"Key": "a", "Value": "1"}]
    cw.set_alarm_state(AlarmName="cpu", StateValue="ALARM", StateReason="t")
    assert state("c")["StateValue"] == "ALARM" and state("top")["StateValue"] == "ALARM"
    cw.set_alarm_state(AlarmName="top", StateValue="OK", StateReason="t")
    assert state("top")["StateValue"] == "OK"

    assert [a["AlarmName"] for a in cw.describe_alarms()["MetricAlarms"]] == ["cpu", "disk"]
    assert "CompositeAlarms" not in cw.describe_alarms() or not cw.describe_alarms()["CompositeAlarms"]
    children = cw.describe_alarms(ChildrenOfAlarmName="c")["MetricAlarms"]
    assert [a["AlarmName"] for a in children] == ["cpu", "disk"]
    assert [a["AlarmName"] for a in cw.describe_alarms(ParentsOfAlarmName="c")["CompositeAlarms"]] == ["top"]
    history = cw.describe_alarm_history(AlarmName="c")["AlarmHistoryItems"]
    assert history[0]["AlarmType"] == "CompositeAlarm"
    assert code(alarm, cw=cw, name="c") == "ValidationError"
    cw.delete_alarms(AlarmNames=["top", "c"])
    assert not cw.describe_alarms(AlarmTypes=["CompositeAlarm"])["CompositeAlarms"]
