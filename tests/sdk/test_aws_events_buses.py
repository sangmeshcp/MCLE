# verifies(L2): aws/events: CreateEventBus, DescribeEventBus, UpdateEventBus, DeleteEventBus, ListEventBuses
# verifies(L2): aws/events: PutPermission, RemovePermission, EnableRule, DisableRule, ListRuleNamesByTarget
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def aws(sandbox):
    url, sb = sandbox
    return lambda name: boto3.client(name, endpoint_url=url, region_name="us-east-1",
                                     aws_access_key_id=sb["access_key"], aws_secret_access_key="x")


def code(call, **kwargs):
    with pytest.raises(ClientError) as e:
        call(**kwargs)
    return e.value.response["Error"]["Code"]


def test_event_buses(aws):
    events = aws("events")
    arn = events.create_event_bus(Name="orders", Tags=[{"Key": "a", "Value": "1"}])["EventBusArn"]
    assert arn.endswith(":event-bus/orders")
    assert code(events.create_event_bus, Name="orders") == "ResourceAlreadyExistsException"
    events.update_event_bus(Name="orders", Description="d")
    assert events.describe_event_bus(Name="orders")["Description"] == "d"
    assert events.describe_event_bus()["Name"] == "default"
    assert [b["Name"] for b in events.list_event_buses()["EventBuses"]] == ["default", "orders"]
    events.tag_resource(ResourceARN=arn, Tags=[{"Key": "b", "Value": "2"}])
    events.untag_resource(ResourceARN=arn, TagKeys=["a"])
    assert events.list_tags_for_resource(ResourceARN=arn)["Tags"] == [{"Key": "b", "Value": "2"}]

    events.put_permission(EventBusName="orders", StatementId="s", Action="events:PutEvents", Principal="111122223333")
    policy = json.loads(events.describe_event_bus(Name="orders")["Policy"])
    assert [s["Sid"] for s in policy["Statement"]] == ["s"]
    events.remove_permission(EventBusName="orders", StatementId="s")
    assert "Policy" not in events.describe_event_bus(Name="orders")
    assert code(events.remove_permission, EventBusName="orders", StatementId="s") == "ResourceNotFoundException"

    assert code(events.delete_event_bus, Name="default") == "ValidationException"
    events.delete_event_bus(Name="orders")
    assert code(events.describe_event_bus, Name="orders") == "ResourceNotFoundException"
    assert code(events.put_rule, Name="r", EventBusName="orders",
                EventPattern='{"source":["a"]}') == "ResourceNotFoundException"


def test_rules_on_a_custom_bus_are_their_own(aws):
    events, sqs = aws("events"), aws("sqs")
    events.create_event_bus(Name="orders")
    queues = {}
    for bus in ("default", "orders"):
        url = sqs.create_queue(QueueName=f"q-{bus}")["QueueUrl"]
        queues[bus] = (url, sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"])
        # The same rule name on each bus.
        rule = events.put_rule(Name="r", EventBusName=bus, EventPattern='{"source":["shop"]}')["RuleArn"]
        events.put_targets(Rule="r", EventBusName=bus, Targets=[{"Id": "q", "Arn": queues[bus][1]}])
    assert rule.endswith(":rule/orders/r")
    described = events.describe_rule(Name="r", EventBusName="orders")
    assert described["Name"] == "r" and described["Arn"] == rule and described["EventBusName"] == "orders"
    assert [(r["Name"], r["EventBusName"]) for r in events.list_rules(EventBusName="orders")["Rules"]] == [("r", "orders")]
    assert [r["EventBusName"] for r in events.list_rules()["Rules"]] == ["default"]
    assert [t["Id"] for t in events.list_targets_by_rule(Rule="r", EventBusName="orders")["Targets"]] == ["q"]
    assert events.list_rule_names_by_target(TargetArn=queues["orders"][1], EventBusName="orders")["RuleNames"] == ["r"]
    assert events.list_rule_names_by_target(TargetArn=queues["orders"][1])["RuleNames"] == []
    events.tag_resource(ResourceARN=rule, Tags=[{"Key": "k", "Value": "v"}])
    assert events.list_tags_for_resource(ResourceARN=rule)["Tags"] == [{"Key": "k", "Value": "v"}]

    def put():
        events.put_events(Entries=[{"EventBusName": "orders", "Source": "shop", "DetailType": "t", "Detail": "{}"}])

    def received(bus):
        got = sqs.receive_message(QueueUrl=queues[bus][0], MaxNumberOfMessages=10).get("Messages", [])
        for m in got:
            sqs.delete_message(QueueUrl=queues[bus][0], ReceiptHandle=m["ReceiptHandle"])
        return len(got)

    put()
    assert (received("orders"), received("default")) == (1, 0)
    events.disable_rule(Name="r", EventBusName="orders")
    assert events.describe_rule(Name="r", EventBusName="orders")["State"] == "DISABLED"
    assert events.describe_rule(Name="r")["State"] == "ENABLED"
    put()
    assert received("orders") == 0
    events.enable_rule(Name="r", EventBusName="orders")
    put()
    assert received("orders") == 1
    assert code(events.enable_rule, Name="nope", EventBusName="orders") == "ResourceNotFoundException"

    assert code(events.delete_event_bus, Name="orders") == "ValidationException"
    events.remove_targets(Rule="r", EventBusName="orders", Ids=["q"])
    events.delete_rule(Name="r", EventBusName="orders")
    events.delete_event_bus(Name="orders")
    assert events.describe_rule(Name="r")["Name"] == "r"
