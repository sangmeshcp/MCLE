# verifies(L2): aws/logs: DeleteRetentionPolicy, TagLogGroup, ListTagsLogGroup, TagResource, ListTagsForResource
# verifies(L2): aws/logs: PutSubscriptionFilter, DescribeSubscriptionFilters, DeleteSubscriptionFilter
import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def logs(sandbox):
    url, sb = sandbox
    return boto3.client("logs", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def group_arn(logs, name):
    g = logs.describe_log_groups(logGroupNamePrefix=name)["logGroups"][0]
    return g["arn"].removesuffix(":*")


def test_retention_policy_lifecycle(logs):
    logs.create_log_group(logGroupName="app")
    logs.put_retention_policy(logGroupName="app", retentionInDays=14)
    assert logs.describe_log_groups(logGroupNamePrefix="app")["logGroups"][0]["retentionInDays"] == 14
    logs.delete_retention_policy(logGroupName="app")
    assert "retentionInDays" not in logs.describe_log_groups(logGroupNamePrefix="app")["logGroups"][0]
    assert code(logs.delete_retention_policy, logGroupName="nope") == "ResourceNotFoundException"
    assert code(logs.put_retention_policy, logGroupName="nope", retentionInDays=7) == "ResourceNotFoundException"


def test_legacy_group_tags(logs):
    logs.create_log_group(logGroupName="tagged", tags={"a": "1"})
    assert logs.list_tags_log_group(logGroupName="tagged")["tags"] == {"a": "1"}
    logs.tag_log_group(logGroupName="tagged", tags={"b": "2", "a": "9"})
    assert logs.list_tags_log_group(logGroupName="tagged")["tags"] == {"a": "9", "b": "2"}
    assert code(logs.list_tags_log_group, logGroupName="nope") == "ResourceNotFoundException"
    assert code(logs.tag_log_group, logGroupName="nope", tags={"a": "1"}) == "ResourceNotFoundException"


def test_resource_tags(logs):
    logs.create_log_group(logGroupName="rt")
    arn = group_arn(logs, "rt")
    assert logs.list_tags_for_resource(resourceArn=arn)["tags"] == {}
    logs.tag_resource(resourceArn=arn, tags={"env": "dev", "team": "x"})
    logs.tag_resource(resourceArn=arn, tags={"env": "prod"})
    assert logs.list_tags_for_resource(resourceArn=arn)["tags"] == {"env": "prod", "team": "x"}
    assert logs.list_tags_log_group(logGroupName="rt")["tags"] == {"env": "prod", "team": "x"}
    missing = arn.replace(":rt", ":missing")
    assert code(logs.list_tags_for_resource, resourceArn=missing) == "ResourceNotFoundException"
    assert code(logs.tag_resource, resourceArn=missing, tags={"a": "b"}) == "ResourceNotFoundException"


def test_subscription_filters(logs):
    logs.create_log_group(logGroupName="sub")
    dest = "arn:aws:lambda:us-east-1:000000000000:function:sink"
    logs.put_subscription_filter(logGroupName="sub", filterName="f1", filterPattern="ERROR", destinationArn=dest)
    logs.put_subscription_filter(logGroupName="sub", filterName="f2", filterPattern="", destinationArn=dest,
                                 distribution="Random")
    fs = logs.describe_subscription_filters(logGroupName="sub")["subscriptionFilters"]
    assert [f["filterName"] for f in fs] == ["f1", "f2"]
    assert fs[0]["filterPattern"] == "ERROR" and fs[0]["destinationArn"] == dest
    assert fs[0]["distribution"] == "ByLogStream" and fs[1]["distribution"] == "Random"
    assert fs[0]["logGroupName"] == "sub" and fs[0]["creationTime"] > 0

    logs.put_subscription_filter(logGroupName="sub", filterName="f1", filterPattern="WARN", destinationArn=dest)
    fs = logs.describe_subscription_filters(logGroupName="sub")["subscriptionFilters"]
    assert len(fs) == 2 and fs[0]["filterPattern"] == "WARN"
    only = logs.describe_subscription_filters(logGroupName="sub", filterNamePrefix="f2")["subscriptionFilters"]
    assert [f["filterName"] for f in only] == ["f2"]

    assert code(logs.put_subscription_filter, logGroupName="sub", filterName="f3", filterPattern="",
                destinationArn=dest) == "LimitExceededException"
    assert code(logs.put_subscription_filter, logGroupName="nope", filterName="f", filterPattern="",
                destinationArn=dest) == "ResourceNotFoundException"

    logs.delete_subscription_filter(logGroupName="sub", filterName="f1")
    assert [f["filterName"] for f in logs.describe_subscription_filters(logGroupName="sub")["subscriptionFilters"]] == ["f2"]
    assert code(logs.delete_subscription_filter, logGroupName="sub", filterName="f1") == "ResourceNotFoundException"
    assert code(logs.describe_subscription_filters, logGroupName="nope") == "ResourceNotFoundException"

    logs.delete_log_group(logGroupName="sub")
    logs.create_log_group(logGroupName="sub")
    assert logs.describe_subscription_filters(logGroupName="sub")["subscriptionFilters"] == []
