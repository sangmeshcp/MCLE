# verifies(L2): aws/sns: SetTopicAttributes, TagResource, ListTagsForResource
# verifies(L2): aws/sns: Subscribe, GetSubscriptionAttributes, SetSubscriptionAttributes, Unsubscribe
# verifies(L2): aws/sns: ListSubscriptions, ListSubscriptionsByTopic
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1",
              aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("sns", **kw), boto3.client("sqs", **kw)


def code(fn, **kw):
    with pytest.raises(ClientError) as e:
        fn(**kw)
    return e.value.response["Error"]["Code"]


def queue(sqs, name):
    url = sqs.create_queue(QueueName=name)["QueueUrl"]
    return sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]


def test_topic_attributes_and_tags(clients):
    sns, _ = clients
    arn = sns.create_topic(Name="t1")["TopicArn"]
    sns.set_topic_attributes(TopicArn=arn, AttributeName="DisplayName", AttributeValue="Orders")
    attrs = sns.get_topic_attributes(TopicArn=arn)["Attributes"]
    assert attrs["Owner"] == arn.split(":")[4]
    assert attrs["DisplayName"] == "Orders"
    assert attrs["TopicArn"] == arn
    sns.set_topic_attributes(TopicArn=arn, AttributeName="DisplayName", AttributeValue="Other")
    assert sns.get_topic_attributes(TopicArn=arn)["Attributes"]["DisplayName"] == "Other"
    assert code(sns.set_topic_attributes, TopicArn=arn.replace("t1", "nope"),
                AttributeName="DisplayName", AttributeValue="x") == "NotFound"

    assert sns.list_tags_for_resource(ResourceArn=arn)["Tags"] == []
    sns.tag_resource(ResourceArn=arn, Tags=[{"Key": "env", "Value": "dev"}, {"Key": "team", "Value": "a"}])
    tags = {t["Key"]: t["Value"] for t in sns.list_tags_for_resource(ResourceArn=arn)["Tags"]}
    assert tags == {"env": "dev", "team": "a"}
    sns.tag_resource(ResourceArn=arn, Tags=[{"Key": "env", "Value": "prod"}])
    tags = {t["Key"]: t["Value"] for t in sns.list_tags_for_resource(ResourceArn=arn)["Tags"]}
    assert tags == {"env": "prod", "team": "a"}
    missing = arn.replace("t1", "nope")
    assert code(sns.list_tags_for_resource, ResourceArn=missing) == "ResourceNotFound"
    assert code(sns.tag_resource, ResourceArn=missing, Tags=[{"Key": "a", "Value": "b"}]) == "ResourceNotFound"


def test_subscription_lifecycle(clients):
    sns, sqs = clients
    topic = sns.create_topic(Name="t2")["TopicArn"]
    q = queue(sqs, "q2")
    sub = sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=q)["SubscriptionArn"]
    assert sub.startswith(topic + ":")
    a = sns.get_subscription_attributes(SubscriptionArn=sub)["Attributes"]
    assert a["TopicArn"] == topic and a["Protocol"] == "sqs" and a["Endpoint"] == q
    assert a["RawMessageDelivery"] == "false" and a["PendingConfirmation"] == "false"

    sns.set_subscription_attributes(SubscriptionArn=sub, AttributeName="RawMessageDelivery", AttributeValue="true")
    pol = json.dumps({"k": ["v"]})
    sns.set_subscription_attributes(SubscriptionArn=sub, AttributeName="FilterPolicy", AttributeValue=pol)
    a = sns.get_subscription_attributes(SubscriptionArn=sub)["Attributes"]
    assert a["RawMessageDelivery"] == "true" and a["FilterPolicy"] == pol
    assert code(sns.set_subscription_attributes, SubscriptionArn=sub, AttributeName="FilterPolicy",
                AttributeValue="{bad") == "InvalidParameter"

    assert [s["SubscriptionArn"] for s in sns.list_subscriptions_by_topic(TopicArn=topic)["Subscriptions"]] == [sub]
    sns.unsubscribe(SubscriptionArn=sub)
    assert sns.list_subscriptions_by_topic(TopicArn=topic)["Subscriptions"] == []
    assert code(sns.get_subscription_attributes, SubscriptionArn=sub) == "NotFound"
    assert code(sns.unsubscribe, SubscriptionArn=sub) == "NotFound"
    assert code(sns.set_subscription_attributes, SubscriptionArn=sub, AttributeName="RawMessageDelivery",
                AttributeValue="true") == "NotFound"


def test_subscribe_validation(clients):
    sns, sqs = clients
    topic = sns.create_topic(Name="t3")["TopicArn"]
    q = queue(sqs, "q3")
    assert code(sns.subscribe, TopicArn=topic.replace("t3", "nope"), Protocol="sqs", Endpoint=q) == "NotFound"
    assert code(sns.subscribe, TopicArn=topic, Protocol="sqs", Endpoint="not-an-arn") == "InvalidParameter"
    assert code(sns.subscribe, TopicArn=topic, Protocol="http", Endpoint="ftp://x") == "InvalidParameter"
    assert code(sns.subscribe, TopicArn=topic, Protocol="sqs", Endpoint=q,
                Attributes={"FilterPolicy": "{bad"}) == "InvalidParameter"
    assert sns.list_subscriptions_by_topic(TopicArn=topic)["Subscriptions"] == []


def test_list_subscriptions(clients):
    sns, sqs = clients
    t1 = sns.create_topic(Name="la")["TopicArn"]
    t2 = sns.create_topic(Name="lb")["TopicArn"]
    s1 = sns.subscribe(TopicArn=t1, Protocol="sqs", Endpoint=queue(sqs, "qa"))["SubscriptionArn"]
    s2 = sns.subscribe(TopicArn=t2, Protocol="sqs", Endpoint=queue(sqs, "qb"))["SubscriptionArn"]
    s3 = sns.subscribe(TopicArn=t2, Protocol="sqs", Endpoint=queue(sqs, "qc"))["SubscriptionArn"]
    allsubs = sns.list_subscriptions()["Subscriptions"]
    assert {s["SubscriptionArn"] for s in allsubs} == {s1, s2, s3}
    assert all(s["Protocol"] == "sqs" and s["Owner"] for s in allsubs)
    by = sns.list_subscriptions_by_topic(TopicArn=t2)["Subscriptions"]
    assert {s["SubscriptionArn"] for s in by} == {s2, s3} and all(s["TopicArn"] == t2 for s in by)
    assert code(sns.list_subscriptions_by_topic, TopicArn=t2.replace("lb", "nope")) == "NotFound"

    sns.delete_topic(TopicArn=t2)
    assert {s["SubscriptionArn"] for s in sns.list_subscriptions()["Subscriptions"]} == {s1}
