# verifies(L2): aws/events: PutPermission, PutEvents
import json

import pytest
from botocore.exceptions import ClientError

from conftest import start
from test_aws_cloudformation import client, code

OTHER = "222222222222"


@pytest.fixture(scope="module")
def enforcing():
    yield from start({"MCLE_IAM": "enforce"})


def user(iam_url, name, statements, keys=()):
    iam = client(iam_url, "iam", *keys)
    iam.create_user(UserName=name)
    key = iam.create_access_key(UserName=name)["AccessKey"]
    iam.put_user_policy(UserName=name, PolicyName="p", PolicyDocument=json.dumps(
        {"Version": "2012-10-17", "Statement": statements}))
    return key["AccessKeyId"], key["SecretAccessKey"]


def put(events, bus=None, source="app"):
    entry = {"Source": source, "DetailType": "t", "Detail": "{}"}
    if bus:
        entry["EventBusName"] = bus
    return events.put_events(Entries=[entry])


def test_identity_policy_is_judged_per_bus(enforcing):
    root = client(enforcing, "events")
    root.create_event_bus(Name="mine")
    keys = user(enforcing, "one-bus", [{
        "Effect": "Allow", "Action": "events:PutEvents",
        "Resource": "arn:aws:events:us-east-1:000000000000:event-bus/mine",
        "Condition": {"StringEquals": {"events:source": "app"}}}])
    events = client(enforcing, "events", *keys)
    assert put(events, "mine")["FailedEntryCount"] == 0
    for bus, source in [(None, "app"), ("mine", "other")]:
        with pytest.raises(ClientError) as e:
            put(events, bus, source)
        assert code(e) == "AccessDeniedException"
    with pytest.raises(ClientError) as e:
        events.put_events(Entries=[
            {"Source": "app", "DetailType": "t", "Detail": "{}", "EventBusName": "mine"},
            {"Source": "app", "DetailType": "t", "Detail": "{}"}])
    assert code(e) == "AccessDeniedException"


def test_cross_account_needs_the_bus_policy(enforcing):
    # A twelve digit access key is that account's root.
    theirs_key = (OTHER, "test")
    theirs = client(enforcing, "events", *theirs_key)
    bus = theirs.create_event_bus(Name="shared")["EventBusArn"]
    assert OTHER in bus
    sqs = client(enforcing, "sqs", *theirs_key)
    queue = sqs.create_queue(QueueName="got")["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    theirs.put_rule(Name="r", EventBusName="shared", EventPattern='{"source":["app"]}')
    theirs.put_targets(Rule="r", EventBusName="shared", Targets=[{"Id": "q", "Arn": arn}])

    keys = user(enforcing, "sender", [{"Effect": "Allow", "Action": "events:PutEvents", "Resource": "*"}])
    sender = client(enforcing, "events", *keys)
    with pytest.raises(ClientError) as e:
        put(sender, bus)
    assert code(e) == "AccessDeniedException"
    theirs.put_permission(EventBusName="shared", StatementId="s", Action="events:PutEvents",
                          Principal="000000000000")
    assert put(sender, bus)["FailedEntryCount"] == 0
    got = sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=2)["Messages"]
    assert json.loads(got[0]["Body"])["account"] == "000000000000"
