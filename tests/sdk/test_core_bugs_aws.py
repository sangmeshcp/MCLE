"""Regressions for small bugs in core services, driven through boto3."""
import boto3
import pytest
from botocore.exceptions import ClientError


def client(url, service, key="test"):
    return boto3.client(service, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=key, aws_secret_access_key="x")


def foreign(arn, part, value):
    parts = arn.split(":")
    parts[part] = value
    return ":".join(parts)


def refused(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


# verifies(L2): dynamodb:TagResource dynamodb:UntagResource kms:TagResource kinesis:TagResource
def test_tag_calls_ignore_no_region_or_account(sandbox):
    url, _ = sandbox
    ddb = client(url, "dynamodb")
    table = ddb.create_table(
        TableName="t", BillingMode="PAY_PER_REQUEST",
        AttributeDefinitions=[{"AttributeName": "k", "AttributeType": "S"}],
        KeySchema=[{"AttributeName": "k", "KeyType": "HASH"}])["TableDescription"]["TableArn"]
    kms = client(url, "kms")
    key = kms.create_key()["KeyMetadata"]["Arn"]
    kinesis = client(url, "kinesis")
    kinesis.create_stream(StreamName="s", ShardCount=1)
    stream = kinesis.describe_stream(StreamName="s")["StreamDescription"]["StreamARN"]
    events = client(url, "events")
    rule = events.put_rule(Name="r", ScheduleExpression="rate(1 hour)")["RuleArn"]

    for part, value in ((3, "eu-west-1"), (4, "999999999999")):
        other = foreign(table, part, value)
        assert refused(lambda: ddb.tag_resource(
            ResourceArn=other, Tags=[{"Key": "a", "Value": "b"}])) == "ResourceNotFoundException"
        assert refused(lambda: ddb.untag_resource(
            ResourceArn=other, TagKeys=["a"])) == "ResourceNotFoundException"
        assert refused(lambda: kms.tag_resource(
            KeyId=foreign(key, part, value),
            Tags=[{"TagKey": "a", "TagValue": "b"}])) == "NotFoundException"
        assert refused(lambda: kinesis.tag_resource(
            ResourceARN=foreign(stream, part, value),
            Tags={"a": "b"})) == "ResourceNotFoundException"
        assert refused(lambda: events.tag_resource(
            ResourceARN=foreign(rule, part, value),
            Tags=[{"Key": "a", "Value": "b"}])) == "ResourceNotFoundException"

    assert ddb.list_tags_of_resource(ResourceArn=table)["Tags"] == []
    ddb.tag_resource(ResourceArn=table, Tags=[{"Key": "a", "Value": "b"}])
    assert ddb.list_tags_of_resource(ResourceArn=table)["Tags"] == [{"Key": "a", "Value": "b"}]


# verifies(L2): ecr:DescribeRepositories
def test_describe_repositories_by_name(sandbox):
    url, _ = sandbox
    ecr = client(url, "ecr")
    for name in ("one", "two", "three"):
        ecr.create_repository(repositoryName=name)
    named = ecr.describe_repositories(repositoryNames=["three", "one"])["repositories"]
    assert sorted(r["repositoryName"] for r in named) == ["one", "three"]
    assert len(ecr.describe_repositories()["repositories"]) == 3
    assert refused(lambda: ecr.describe_repositories(
        repositoryNames=["one", "absent"])) == "RepositoryNotFoundException"
