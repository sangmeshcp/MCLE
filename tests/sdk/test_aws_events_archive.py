# verifies(L2): aws/events: CreateArchive, DescribeArchive, UpdateArchive, DeleteArchive, ListArchives
# verifies(L2): aws/events: StartReplay, DescribeReplay, CancelReplay, ListReplays
import datetime as dt
import json
import time

import boto3
import pytest
from botocore.exceptions import ClientError


def code(call):
    with pytest.raises(ClientError) as e:
        call()
    return e.value.response["Error"]["Code"]


def test_archive_and_replay(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1", aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    events, sqs = boto3.client("events", **kw), boto3.client("sqs", **kw)
    bus = events.describe_event_bus()["Arn"]
    queue = sqs.create_queue(QueueName="replayed")["QueueUrl"]
    queue_arn = sqs.get_queue_attributes(QueueUrl=queue, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]

    made = events.create_archive(ArchiveName="orders", EventSourceArn=bus, EventPattern=json.dumps({"source": ["shop"]}))
    assert made["State"] == "ENABLED"
    assert code(lambda: events.create_archive(ArchiveName="orders", EventSourceArn=bus)) == "ResourceAlreadyExistsException"
    assert code(lambda: events.create_archive(ArchiveName="x", EventSourceArn=bus + "-no")) == "ResourceNotFoundException"
    put = lambda source: events.put_events(Entries=[{"Source": source, "DetailType": "t", "Detail": '{"n":1}'}])
    put("shop")
    put("other")
    got = events.describe_archive(ArchiveName="orders")
    assert got["EventCount"] == 1 and got["SizeBytes"] > 0 and got["EventSourceArn"] == bus
    events.update_archive(ArchiveName="orders", Description="d", RetentionDays=3)
    assert events.describe_archive(ArchiveName="orders")["RetentionDays"] == 3
    assert [a["ArchiveName"] for a in events.list_archives(NamePrefix="ord")["Archives"]] == ["orders"]

    # Rules made after the events were received see them only through the replay.
    rule = events.put_rule(Name="to-queue", EventPattern=json.dumps({"source": ["shop"]}))["RuleArn"]
    events.put_targets(Rule="to-queue", Targets=[{"Id": "q", "Arn": queue_arn}])
    now = dt.datetime.now(dt.timezone.utc)
    window = dict(EventSourceArn=made["ArchiveArn"], EventStartTime=now - dt.timedelta(hours=1),
                  EventEndTime=now + dt.timedelta(hours=1))
    started = events.start_replay(ReplayName="again", Destination={"Arn": bus, "FilterArns": [rule]}, **window)
    assert started["State"] == "STARTING"
    assert code(lambda: events.start_replay(ReplayName="again", Destination={"Arn": bus}, **window)) == "ResourceAlreadyExistsException"
    message = json.loads(sqs.receive_message(QueueUrl=queue, WaitTimeSeconds=10)["Messages"][0]["Body"])
    assert message["replay-name"] == "again" and message["detail"] == {"n": 1}
    for _ in range(50):
        replay = events.describe_replay(ReplayName="again")
        if replay["State"] == "COMPLETED":
            break
        time.sleep(0.1)
    assert replay["State"] == "COMPLETED" and replay["EventLastReplayedTime"]
    assert code(lambda: events.cancel_replay(ReplayName="again")) == "IllegalStatusException"

    events.start_replay(ReplayName="stopped", Destination={"Arn": bus}, **window)
    assert events.cancel_replay(ReplayName="stopped")["State"] == "CANCELLING"
    assert events.describe_replay(ReplayName="stopped")["State"] == "CANCELLED"
    assert [r["ReplayName"] for r in events.list_replays(State="CANCELLED")["Replays"]] == ["stopped"]
    events.delete_archive(ArchiveName="orders")
    assert code(lambda: events.describe_archive(ArchiveName="orders")) == "ResourceNotFoundException"
