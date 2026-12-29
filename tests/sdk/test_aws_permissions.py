# verifies(L2): aws/sqs: AddPermission, RemovePermission
# verifies(L2): aws/sns: AddPermission, RemovePermission
# verifies(L2): aws/sts: GetAccessKeyInfo
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code

OTHER = "222222222222"


def test_add_and_remove(sandbox):
    url, sb = sandbox
    sqs = client(url, "sqs", sb["access_key"])
    q = sqs.create_queue(QueueName="q")["QueueUrl"]
    sqs.add_permission(QueueUrl=q, Label="a", AWSAccountIds=[OTHER], Actions=["SendMessage"])
    doc = json.loads(sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["Policy"])["Attributes"]["Policy"])
    assert doc["Statement"][0]["Sid"] == "a" and doc["Statement"][0]["Action"] == ["sqs:SendMessage"]
    with pytest.raises(ClientError) as e:
        sqs.add_permission(QueueUrl=q, Label="a", AWSAccountIds=[OTHER], Actions=["SendMessage"])
    assert "Already exists" in e.value.response["Error"]["Message"]
    sqs.remove_permission(QueueUrl=q, Label="a")
    with pytest.raises(ClientError):
        sqs.remove_permission(QueueUrl=q, Label="a")

    sns = client(url, "sns", sb["access_key"])
    topic = sns.create_topic(Name="t")["TopicArn"]
    sns.add_permission(TopicArn=topic, Label="a", AWSAccountId=[OTHER], ActionName=["Publish"])
    doc = json.loads(sns.get_topic_attributes(TopicArn=topic)["Attributes"]["Policy"])
    assert doc["Statement"][-1]["Action"] == ["sns:Publish"]
    sns.remove_permission(TopicArn=topic, Label="a")
    doc = json.loads(sns.get_topic_attributes(TopicArn=topic)["Attributes"]["Policy"])
    assert doc["Statement"] == []

    sts = client(url, "sts", sb["access_key"])
    assert sts.get_access_key_info(AccessKeyId="AKIAIOSFODNN7EXAMPLE")["Account"] == "000000000000"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def test_permission_opens_the_queue_to_another_account(enforcing):
    sqs = client(enforcing, "sqs")
    q = sqs.create_queue(QueueName="q")["QueueUrl"]
    iam = client(enforcing, "iam", OTHER, "test")
    iam.create_user(UserName="u")
    key = iam.create_access_key(UserName="u")["AccessKey"]
    iam.put_user_policy(UserName="u", PolicyName="p", PolicyDocument=json.dumps({
        "Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "sqs:SendMessage", "Resource": "*"}]}))
    theirs = client(enforcing, "sqs", key["AccessKeyId"], key["SecretAccessKey"])
    with pytest.raises(ClientError) as e:
        theirs.send_message(QueueUrl=q, MessageBody="x")
    assert code(e) in ("AccessDenied", "AccessDeniedException")
    sqs.add_permission(QueueUrl=q, Label="them", AWSAccountIds=[OTHER], Actions=["SendMessage"])
    assert theirs.send_message(QueueUrl=q, MessageBody="x")["MessageId"]
    sts = client(enforcing, "sts")
    assert sts.get_access_key_info(AccessKeyId=key["AccessKeyId"])["Account"] == OTHER
