# verifies(L2): aws/sqs: CreateQueue, GetQueueUrl, ListQueues, DeleteQueue
# verifies(L2): aws/sqs: GetQueueAttributes, SetQueueAttributes
# verifies(L2): aws/sqs: TagQueue, ListQueueTags
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def sqs(sandbox):
    url, sb = sandbox
    return boto3.client("sqs", endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


MISSING = "AWS.SimpleQueueService.NonExistentQueue"


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def test_create_get_url_list_delete(sqs):
    url = sqs.create_queue(QueueName="alpha")["QueueUrl"]
    assert url.endswith("/alpha")
    assert sqs.create_queue(QueueName="alpha")["QueueUrl"] == url
    assert code(sqs.create_queue, QueueName="alpha", Attributes={"VisibilityTimeout": "99"}) == "QueueAlreadyExists"
    assert sqs.get_queue_url(QueueName="alpha")["QueueUrl"] == url
    assert code(sqs.get_queue_url, QueueName="nope") == MISSING

    sqs.create_queue(QueueName="alpha-two")
    sqs.create_queue(QueueName="beta")
    names = sorted(u.rsplit("/", 1)[1] for u in sqs.list_queues()["QueueUrls"])
    assert names == ["alpha", "alpha-two", "beta"]
    pre = sorted(u.rsplit("/", 1)[1] for u in sqs.list_queues(QueueNamePrefix="alpha")["QueueUrls"])
    assert pre == ["alpha", "alpha-two"]
    assert "QueueUrls" not in sqs.list_queues(QueueNamePrefix="zzz")

    sqs.delete_queue(QueueUrl=url)
    assert code(sqs.get_queue_url, QueueName="alpha") == MISSING
    assert code(sqs.get_queue_attributes, QueueUrl=url) == MISSING
    assert code(sqs.delete_queue, QueueUrl=url) == MISSING
    assert sorted(u.rsplit("/", 1)[1] for u in sqs.list_queues(QueueNamePrefix="alpha")["QueueUrls"]) == ["alpha-two"]


def test_list_queues_paginates(sqs):
    for i in range(5):
        sqs.create_queue(QueueName=f"p{i}")
    seen = []
    for page in sqs.get_paginator("list_queues").paginate(PaginationConfig={"PageSize": 2}):
        seen += page.get("QueueUrls", [])
    assert sorted(u.rsplit("/", 1)[1] for u in seen) == [f"p{i}" for i in range(5)]
    first = sqs.list_queues(MaxResults=2)
    assert len(first["QueueUrls"]) == 2 and first["NextToken"]
    rest = sqs.list_queues(MaxResults=10, NextToken=first["NextToken"])
    assert len(rest["QueueUrls"]) == 3 and "NextToken" not in rest


def test_attributes(sqs):
    url = sqs.create_queue(QueueName="attrs", Attributes={"VisibilityTimeout": "45", "DelaySeconds": "3"})["QueueUrl"]
    a = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["All"])["Attributes"]
    assert a["VisibilityTimeout"] == "45" and a["DelaySeconds"] == "3"
    assert a["QueueArn"].endswith(":attrs")
    assert a["ApproximateNumberOfMessages"] == "0"
    assert a["MessageRetentionPeriod"] == "345600"

    only = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["VisibilityTimeout"])["Attributes"]
    assert only == {"VisibilityTimeout": "45"}

    sqs.set_queue_attributes(QueueUrl=url, Attributes={"VisibilityTimeout": "10", "ReceiveMessageWaitTimeSeconds": "2"})
    a = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["All"])["Attributes"]
    assert a["VisibilityTimeout"] == "10" and a["ReceiveMessageWaitTimeSeconds"] == "2"
    assert a["DelaySeconds"] == "3"

    policy = json.dumps({"Version": "2012-10-17", "Statement": []})
    sqs.set_queue_attributes(QueueUrl=url, Attributes={"Policy": policy})
    got = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["Policy"])["Attributes"]
    assert json.loads(got["Policy"]) == json.loads(policy)

    sqs.send_message(QueueUrl=url, MessageBody="x", DelaySeconds=30)
    a = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["All"])["Attributes"]
    assert a["ApproximateNumberOfMessagesDelayed"] == "1" and a["ApproximateNumberOfMessages"] == "0"

    assert code(sqs.set_queue_attributes, QueueUrl=url + "x", Attributes={"VisibilityTimeout": "1"}) == MISSING


def test_tags(sqs):
    url = sqs.create_queue(QueueName="tagged", tags={"env": "dev"})["QueueUrl"]
    assert sqs.list_queue_tags(QueueUrl=url)["Tags"] == {"env": "dev"}
    sqs.tag_queue(QueueUrl=url, Tags={"team": "a", "env": "prod"})
    assert sqs.list_queue_tags(QueueUrl=url)["Tags"] == {"env": "prod", "team": "a"}
    assert code(sqs.tag_queue, QueueUrl=url + "x", Tags={"a": "b"}) == MISSING
    assert code(sqs.list_queue_tags, QueueUrl=url + "x") == MISSING


def test_aws_queue_url_names_the_same_queue(sqs):
    """Terraform imports a queue only by its address at AWS."""
    account = sqs.create_queue(QueueName="mine")["QueueUrl"].split("/")[-2]
    url = f"https://sqs.us-east-1.amazonaws.com/{account}/mine"
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    assert arn == f"arn:aws:sqs:us-east-1:{account}:mine"
    sqs.set_queue_attributes(QueueUrl=url, Attributes={"DelaySeconds": "3"})
    sqs.tag_queue(QueueUrl=url, Tags={"a": "b"})
    assert sqs.list_queue_tags(QueueUrl=url)["Tags"] == {"a": "b"}
    sqs.delete_queue(QueueUrl=url)
    assert code(sqs.get_queue_url, QueueName="mine") == MISSING
