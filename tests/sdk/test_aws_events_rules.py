# verifies(L2): aws/events: PutRule, DescribeRule, ListRules, DeleteRule
# verifies(L2): aws/events: PutTargets, RemoveTargets, ListTargetsByRule
# verifies(L2): aws/events: TagResource, ListTagsForResource
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def ev(sandbox):
    url, sb = sandbox
    return boto3.client("events", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_rule_lifecycle(ev):
    pattern = json.dumps({"source": ["shop"]})
    out = ev.put_rule(Name="r1", EventPattern=pattern, Description="first")
    assert out["RuleArn"].endswith(":rule/r1")
    ev.put_rule(Name="r2", ScheduleExpression="rate(5 minutes)", State="DISABLED")
    ev.put_rule(Name="other-3", EventPattern=pattern)

    d = ev.describe_rule(Name="r1")
    assert d["Name"] == "r1" and d["State"] == "ENABLED" and d["Description"] == "first"
    assert d["EventPattern"] == pattern and d["EventBusName"] == "default"
    assert d["Arn"] == out["RuleArn"]
    d2 = ev.describe_rule(Name="r2")
    assert d2["State"] == "DISABLED" and d2["ScheduleExpression"] == "rate(5 minutes)"

    names = sorted(r["Name"] for r in ev.list_rules()["Rules"])
    assert names == ["other-3", "r1", "r2"]
    assert sorted(r["Name"] for r in ev.list_rules(NamePrefix="r")["Rules"]) == ["r1", "r2"]

    ev.put_rule(Name="r1", EventPattern=pattern, Description="second", State="DISABLED")
    d = ev.describe_rule(Name="r1")
    assert d["Description"] == "second" and d["State"] == "DISABLED"

    ev.delete_rule(Name="r1")
    assert code(ev.describe_rule, Name="r1") == "ResourceNotFoundException"
    assert sorted(r["Name"] for r in ev.list_rules()["Rules"]) == ["other-3", "r2"]
    assert code(ev.delete_rule, Name="r1") == "ResourceNotFoundException"
    assert code(ev.put_rule, Name="bad", EventPattern="{not json") == "InvalidEventPatternException"


def test_targets(ev):
    ev.put_rule(Name="t", EventPattern=json.dumps({"source": ["a"]}))
    arn1 = "arn:aws:sqs:us-east-1:000000000000:q1"
    arn2 = "arn:aws:sqs:us-east-1:000000000000:q2"
    out = ev.put_targets(Rule="t", Targets=[{"Id": "a", "Arn": arn1}, {"Id": "b", "Arn": arn2, "Input": "{}"}])
    assert out["FailedEntryCount"] == 0 and out["FailedEntries"] == []

    ts = {t["Id"]: t for t in ev.list_targets_by_rule(Rule="t")["Targets"]}
    assert set(ts) == {"a", "b"} and ts["a"]["Arn"] == arn1 and ts["b"]["Input"] == "{}"

    ev.put_targets(Rule="t", Targets=[{"Id": "a", "Arn": arn2}])
    ts = {t["Id"]: t for t in ev.list_targets_by_rule(Rule="t")["Targets"]}
    assert set(ts) == {"a", "b"} and ts["a"]["Arn"] == arn2

    out = ev.remove_targets(Rule="t", Ids=["a"])
    assert out["FailedEntryCount"] == 0
    assert [t["Id"] for t in ev.list_targets_by_rule(Rule="t")["Targets"]] == ["b"]

    assert code(ev.put_targets, Rule="nope", Targets=[{"Id": "a", "Arn": arn1}]) == "ResourceNotFoundException"
    assert code(ev.list_targets_by_rule, Rule="nope") == "ResourceNotFoundException"
    assert code(ev.remove_targets, Rule="nope", Ids=["a"]) == "ResourceNotFoundException"


def test_tags(ev):
    arn = ev.put_rule(Name="tg", EventPattern=json.dumps({"source": ["a"]}))["RuleArn"]
    assert ev.list_tags_for_resource(ResourceARN=arn)["Tags"] == []
    ev.tag_resource(ResourceARN=arn, Tags=[{"Key": "env", "Value": "dev"}, {"Key": "team", "Value": "x"}])
    tags = {t["Key"]: t["Value"] for t in ev.list_tags_for_resource(ResourceARN=arn)["Tags"]}
    assert tags == {"env": "dev", "team": "x"}
    ev.tag_resource(ResourceARN=arn, Tags=[{"Key": "env", "Value": "prod"}])
    tags = {t["Key"]: t["Value"] for t in ev.list_tags_for_resource(ResourceARN=arn)["Tags"]}
    assert tags == {"env": "prod", "team": "x"}

    missing = "arn:aws:events:us-east-1:000000000000:rule/missing"
    assert code(ev.list_tags_for_resource, ResourceARN=missing) == "ResourceNotFoundException"
    assert code(ev.tag_resource, ResourceARN=missing, Tags=[{"Key": "a", "Value": "b"}]) == "ResourceNotFoundException"
