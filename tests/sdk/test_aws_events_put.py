# verifies(L2): aws/events: PutEvents, TestEventPattern
import json

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1",
              aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("events", **kw), boto3.client("sqs", **kw)


def queue(sqs, name, **attrs):
    url = sqs.create_queue(QueueName=name, Attributes=attrs)["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    return url, arn


def bodies(sqs, url):
    msgs = sqs.receive_message(QueueUrl=url, MaxNumberOfMessages=10).get("Messages", [])
    return [m["Body"] for m in msgs]


def test_rules_route_events_to_queues(clients):
    ev, sqs = clients
    all_url, all_arn = queue(sqs, "orders-all")
    big_url, big_arn = queue(sqs, "orders-big")
    ev.put_rule(Name="orders", EventPattern=json.dumps({"source": ["shop"], "detail-type": ["Order"]}))
    ev.put_rule(Name="big", EventPattern=json.dumps({"source": ["shop"], "detail": {"total": [{"numeric": [">", 100]}]}}))
    ev.put_rule(Name="off", State="DISABLED", EventPattern=json.dumps({"source": ["shop"]}))
    ev.put_targets(Rule="orders", Targets=[{"Id": "q", "Arn": all_arn}])
    ev.put_targets(Rule="big", Targets=[{"Id": "q", "Arn": big_arn, "InputTransformer": {
        "InputPathsMap": {"t": "$.detail.total"}, "InputTemplate": '{"total": <t>}'}}])
    ev.put_targets(Rule="off", Targets=[{"Id": "q", "Arn": big_arn}])

    out = ev.put_events(Entries=[
        {"Source": "shop", "DetailType": "Order", "Detail": json.dumps({"total": 250}), "Resources": ["r1"]},
        {"Source": "shop", "DetailType": "Order", "Detail": json.dumps({"total": 5})},
        {"Source": "other", "DetailType": "Order", "Detail": "{}"},
        {"Source": "shop", "DetailType": "Order"},
    ])
    assert out["FailedEntryCount"] == 1
    assert out["Entries"][3]["ErrorCode"] == "InvalidArgument"
    first = out["Entries"][0]["EventId"]

    events = [json.loads(b) for b in bodies(sqs, all_url)]
    assert len(events) == 2
    e = next(x for x in events if x["id"] == first)
    assert e["source"] == "shop" and e["detail-type"] == "Order" and e["resources"] == ["r1"]
    assert e["detail"] == {"total": 250} and e["account"] and e["region"] == "us-east-1"
    assert [json.loads(b) for b in bodies(sqs, big_url)] == [{"total": 250}]


def test_custom_bus_and_patterns(clients):
    ev, sqs = clients
    url, arn = queue(sqs, "audit")
    ev.put_rule(Name="audit", EventBusName="default", EventPattern=json.dumps({"source": [{"prefix": "app."}]}))
    ev.put_targets(Rule="audit", Targets=[{"Id": "q", "Arn": arn, "Input": '"seen"'}])
    ev.put_events(Entries=[{"Source": "app.a", "DetailType": "x", "Detail": "{}"},
                           {"Source": "app.b", "DetailType": "x", "Detail": "{}", "EventBusName": "other"}])
    assert bodies(sqs, url) == ['"seen"']

    event = json.dumps({"id": "1", "source": "app.a", "detail-type": "x", "account": "1", "time": "2026-01-01T00:00:00Z",
                        "region": "us-east-1", "resources": [], "detail": {"n": 3}})
    assert ev.test_event_pattern(EventPattern=json.dumps({"detail": {"n": [3]}}), Event=event)["Result"]
    assert not ev.test_event_pattern(EventPattern=json.dumps({"source": ["b"]}), Event=event)["Result"]
    with pytest.raises(ClientError) as e:
        ev.put_rule(Name="bad", EventPattern=json.dumps({"source": "shop"}))
    assert e.value.response["Error"]["Code"] == "InvalidEventPatternException"
