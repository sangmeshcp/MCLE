# verifies(L2): aws/s3: PutBucketNotificationConfiguration, GetBucketNotificationConfiguration
# verifies(L2): aws/s3: PutBucketLifecycleConfiguration, GetBucketLifecycleConfiguration, DeleteBucketLifecycle
import json

import boto3
import pytest
import requests

from conftest import start


@pytest.fixture(scope="module")
def url():
    yield from start()


def client(url, svc):
    return boto3.client(svc, endpoint_url=url, region_name="us-east-1",
                        aws_access_key_id="AKIAMCLE", aws_secret_access_key="secret")


def drain(sqs, q, n, wait=2):
    got = []
    while len(got) < n:
        msgs = sqs.receive_message(QueueUrl=q, MaxNumberOfMessages=10, WaitTimeSeconds=wait).get("Messages", [])
        if not msgs:
            break
        for m in msgs:
            sqs.delete_message(QueueUrl=q, ReceiptHandle=m["ReceiptHandle"])
            got.append(json.loads(m["Body"]))
    return got


def test_notifications_to_queue_topic_and_eventbridge(url):
    s3, sqs, sns, ev = (client(url, s) for s in ("s3", "sqs", "sns", "events"))
    s3.create_bucket(Bucket="events")
    direct = sqs.create_queue(QueueName="direct")["QueueUrl"]
    via_topic = sqs.create_queue(QueueName="via-topic")["QueueUrl"]
    via_bus = sqs.create_queue(QueueName="via-bus")["QueueUrl"]
    arn = lambda q: sqs.get_queue_attributes(QueueUrl=q, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    topic = sns.create_topic(Name="deletes")["TopicArn"]
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn(via_topic),
                  Attributes={"RawMessageDelivery": "true"})
    ev.put_rule(Name="s3", EventPattern=json.dumps({"source": ["aws.s3"], "detail-type": ["Object Created"]}))
    ev.put_targets(Rule="s3", Targets=[{"Id": "q", "Arn": arn(via_bus)}])

    s3.put_bucket_notification_configuration(Bucket="events", NotificationConfiguration={
        "QueueConfigurations": [{"Id": "uploads", "QueueArn": arn(direct), "Events": ["s3:ObjectCreated:*"],
                                 "Filter": {"Key": {"FilterRules": [{"Name": "prefix", "Value": "in/"}]}}}],
        "TopicConfigurations": [{"Id": "deletes", "TopicArn": topic, "Events": ["s3:ObjectRemoved:*"]}],
        "EventBridgeConfiguration": {},
    })
    conf = s3.get_bucket_notification_configuration(Bucket="events")
    assert conf["QueueConfigurations"][0]["Id"] == "uploads" and "EventBridgeConfiguration" in conf
    assert drain(sqs, direct, 1)[0]["Event"] == "s3:TestEvent"
    assert drain(sqs, via_topic, 1)[0]["Event"] == "s3:TestEvent"

    s3.put_object(Bucket="events", Key="in/a b.json", Body=b"hello")
    s3.put_object(Bucket="events", Key="out/skip.txt", Body=b"x")
    s3.copy_object(Bucket="events", Key="in/copy.json", CopySource="events/in/a b.json")
    s3.delete_object(Bucket="events", Key="in/a b.json")

    created = [r for m in drain(sqs, direct, 2) for r in m["Records"]]
    assert sorted(r["eventName"] for r in created) == ["ObjectCreated:Copy", "ObjectCreated:Put"]
    first = next(r for r in created if r["eventName"] == "ObjectCreated:Put")
    assert first["eventSource"] == "aws:s3" and first["awsRegion"] == "us-east-1"
    assert first["s3"]["configurationId"] == "uploads"
    assert first["s3"]["bucket"]["arn"] == "arn:aws:s3:::events"
    assert first["s3"]["object"]["key"] == "in/a%20b.json"
    assert first["s3"]["object"]["size"] == 5
    assert first["s3"]["object"]["eTag"] == "5d41402abc4b2a76b9719d911017c592"

    removed = drain(sqs, via_topic, 1)[0]["Records"][0]
    assert removed["eventName"] == "ObjectRemoved:Delete" and removed["s3"]["configurationId"] == "deletes"

    bus = drain(sqs, via_bus, 3)
    assert {e["detail"]["object"]["key"] for e in bus} == {"in/a b.json", "out/skip.txt", "in/copy.json"}
    assert all(e["source"] == "aws.s3" and e["resources"] == ["arn:aws:s3:::events"] for e in bus)
    assert sorted(e["detail"]["reason"] for e in bus) == ["CopyObject", "PutObject", "PutObject"]


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_lifecycle_expiration(fixed):
    url = fixed
    s3 = client(url, "s3")
    s3.create_bucket(Bucket="aging")
    s3.put_bucket_versioning(Bucket="aging", VersioningConfiguration={"Status": "Enabled"})
    s3.put_bucket_lifecycle_configuration(Bucket="aging", LifecycleConfiguration={"Rules": [
        {"ID": "tmp", "Status": "Enabled", "Filter": {"Prefix": "tmp/"}, "Expiration": {"Days": 1}},
        {"ID": "old", "Status": "Enabled", "Filter": {},
         "NoncurrentVersionExpiration": {"NoncurrentDays": 2},
         "AbortIncompleteMultipartUpload": {"DaysAfterInitiation": 1}},
        {"ID": "off", "Status": "Disabled", "Filter": {"Prefix": "keep/"}, "Expiration": {"Days": 1}},
    ]})
    assert len(s3.get_bucket_lifecycle_configuration(Bucket="aging")["Rules"]) == 3
    s3.put_object(Bucket="aging", Key="tmp/a", Body=b"1")
    s3.put_object(Bucket="aging", Key="keep/b", Body=b"1")
    s3.put_object(Bucket="aging", Key="keep/b", Body=b"2")
    s3.create_multipart_upload(Bucket="aging", Key="big")

    # S3 rounds expiry up to midnight UTC: one day after Jan 1 10:00 is Jan 3 00:00.
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 39 * 3600 * 1000})
    assert [o["Key"] for o in s3.list_objects_v2(Bucket="aging")["Contents"]] == ["keep/b"]
    versions = s3.list_object_versions(Bucket="aging")
    assert [m["Key"] for m in versions["DeleteMarkers"]] == ["tmp/a"]
    assert len([v for v in versions["Versions"] if v["Key"] == "keep/b"]) == 2
    assert s3.list_multipart_uploads(Bucket="aging").get("Uploads", []) == []

    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 3 * 86400 * 1000})
    versions = s3.list_object_versions(Bucket="aging")
    assert [(v["Key"], v["IsLatest"]) for v in versions["Versions"]] == [("keep/b", True)]

    s3.delete_bucket_lifecycle(Bucket="aging")
    with pytest.raises(s3.exceptions.ClientError) as e:
        s3.get_bucket_lifecycle_configuration(Bucket="aging")
    assert e.value.response["Error"]["Code"] == "NoSuchLifecycleConfiguration"
