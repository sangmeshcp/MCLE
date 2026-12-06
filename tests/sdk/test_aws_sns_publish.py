# verifies(L2): aws/sns: Publish, PublishBatch, ConfirmSubscription
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import boto3
import pytest
from botocore.exceptions import ClientError


@pytest.fixture
def clients(sandbox):
    url, sb = sandbox
    kw = dict(endpoint_url=url, region_name="us-east-1",
              aws_access_key_id=sb["access_key"], aws_secret_access_key="x")
    return boto3.client("sns", **kw), boto3.client("sqs", **kw)


def queue(sqs, name, **attrs):
    url = sqs.create_queue(QueueName=name, Attributes=attrs)["QueueUrl"]
    arn = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=["QueueArn"])["Attributes"]["QueueArn"]
    return url, arn


def bodies(sqs, url):
    msgs = sqs.receive_message(QueueUrl=url, MaxNumberOfMessages=10, MessageAttributeNames=["All"]).get("Messages", [])
    for m in msgs:
        sqs.delete_message(QueueUrl=url, ReceiptHandle=m["ReceiptHandle"])
    return msgs


def test_fan_out_to_queues_with_filters(clients):
    sns, sqs = clients
    topic = sns.create_topic(Name="orders")["TopicArn"]
    all_url, all_arn = queue(sqs, "all")
    raw_url, raw_arn = queue(sqs, "raw")
    big_url, big_arn = queue(sqs, "big")
    body_url, body_arn = queue(sqs, "paid")
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=all_arn)
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=raw_arn, Attributes={"RawMessageDelivery": "true"})
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=big_arn, Attributes={
        "FilterPolicy": json.dumps({"total": [{"numeric": [">=", 100]}], "region": ["eu", "us"]})})
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=body_arn, Attributes={
        "FilterPolicyScope": "MessageBody", "FilterPolicy": json.dumps({"status": ["paid"]})})

    attrs = {"total": {"DataType": "Number", "StringValue": "250"},
             "region": {"DataType": "String", "StringValue": "eu"}}
    sent = sns.publish(TopicArn=topic, Message=json.dumps({"status": "paid"}), Subject="s", MessageAttributes=attrs)
    sns.publish(TopicArn=topic, Message=json.dumps({"status": "new"}),
                MessageAttributes={"total": {"DataType": "Number", "StringValue": "5"}})

    wrapped = [json.loads(m["Body"]) for m in bodies(sqs, all_url)]
    assert len(wrapped) == 2
    first = next(w for w in wrapped if w["MessageId"] == sent["MessageId"])
    assert first["Type"] == "Notification" and first["TopicArn"] == topic and first["Subject"] == "s"
    assert first["MessageAttributes"]["total"] == {"Type": "Number", "Value": "250"}

    raw = bodies(sqs, raw_url)
    assert sorted(m["Body"] for m in raw) == ['{"status": "new"}', '{"status": "paid"}']
    paid = next(m for m in raw if "paid" in m["Body"])
    assert paid["MessageAttributes"]["region"]["StringValue"] == "eu"

    assert [json.loads(m["Body"])["MessageId"] for m in bodies(sqs, big_url)] == [sent["MessageId"]]
    assert [json.loads(json.loads(m["Body"])["Message"]) for m in bodies(sqs, body_url)] == [{"status": "paid"}]

    with pytest.raises(ClientError) as e:
        sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=all_arn,
                      Attributes={"FilterPolicy": json.dumps({"a": [{"bogus": 1}]})})
    assert e.value.response["Error"]["Code"] == "InvalidParameter"
    with pytest.raises(sns.exceptions.NotFoundException):
        sns.publish(TopicArn=topic + "-gone", Message="x")


def test_structured_messages_batches_and_fifo(clients):
    sns, sqs = clients
    topic = sns.create_topic(Name="multi")["TopicArn"]
    url, arn = queue(sqs, "multi-q")
    sns.subscribe(TopicArn=topic, Protocol="sqs", Endpoint=arn, Attributes={"RawMessageDelivery": "true"})
    sns.publish(TopicArn=topic, MessageStructure="json", Message=json.dumps({"default": "d", "sqs": "for sqs"}))
    with pytest.raises(ClientError):
        sns.publish(TopicArn=topic, MessageStructure="json", Message=json.dumps({"sqs": "x"}))
    r = sns.publish_batch(TopicArn=topic, PublishBatchRequestEntries=[
        {"Id": "1", "Message": "one"}, {"Id": "2", "Message": "two"}])
    assert sorted(x["Id"] for x in r["Successful"]) == ["1", "2"] and r["Failed"] == []
    assert sorted(m["Body"] for m in bodies(sqs, url)) == ["for sqs", "one", "two"]

    ftopic = sns.create_topic(Name="events.fifo", Attributes={
        "FifoTopic": "true", "ContentBasedDeduplication": "true"})["TopicArn"]
    furl, farn = queue(sqs, "events.fifo", FifoQueue="true")
    sns.subscribe(TopicArn=ftopic, Protocol="sqs", Endpoint=farn, Attributes={"RawMessageDelivery": "true"})
    first = sns.publish(TopicArn=ftopic, Message="e1", MessageGroupId="g")
    assert first["SequenceNumber"]
    sns.publish(TopicArn=ftopic, Message="e1", MessageGroupId="g")  # deduplicated by content
    sns.publish(TopicArn=ftopic, Message="e2", MessageGroupId="g")
    with pytest.raises(ClientError):
        sns.publish(TopicArn=ftopic, Message="no group")
    got = []
    for _ in range(2):
        m = sqs.receive_message(QueueUrl=furl)["Messages"][0]
        got.append(m["Body"])
        sqs.delete_message(QueueUrl=furl, ReceiptHandle=m["ReceiptHandle"])
    assert got == ["e1", "e2"]
    assert "Messages" not in sqs.receive_message(QueueUrl=furl)


class _Hook(BaseHTTPRequestHandler):
    received = []

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"])).decode()
        _Hook.received.append((dict(self.headers), body))
        self.send_response(200)
        self.end_headers()

    def log_message(self, *args):
        pass


def wait_for(pred, timeout=5):
    end = time.time() + timeout
    while time.time() < end:
        hit = pred()
        if hit:
            return hit
        time.sleep(0.05)
    raise AssertionError("timed out")


def test_http_endpoints_confirm_then_receive(clients):
    sns, _ = clients
    server = HTTPServer(("127.0.0.1", 0), _Hook)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    endpoint = f"http://127.0.0.1:{server.server_port}/hook"
    try:
        topic = sns.create_topic(Name="web")["TopicArn"]
        sub = sns.subscribe(TopicArn=topic, Protocol="http", Endpoint=endpoint)
        assert sub["SubscriptionArn"] == "pending confirmation"
        headers, body = wait_for(lambda: next(
            (r for r in _Hook.received if json.loads(r[1]).get("TopicArn") == topic), None))
        confirm = json.loads(body)
        assert confirm["Type"] == "SubscriptionConfirmation"
        assert headers["x-amz-sns-message-type"] == "SubscriptionConfirmation"

        sns.publish(TopicArn=topic, Message="before confirmation")
        arn = sns.confirm_subscription(TopicArn=topic, Token=confirm["Token"])["SubscriptionArn"]
        assert arn.startswith(topic + ":")
        assert sns.get_subscription_attributes(SubscriptionArn=arn)["Attributes"]["PendingConfirmation"] == "false"

        sns.publish(TopicArn=topic, Message="hello web")
        headers, body = wait_for(lambda: next(
            (r for r in _Hook.received if json.loads(r[1]).get("Type") == "Notification"), None))
        note = json.loads(body)
        assert note["Message"] == "hello web"
        assert headers["x-amz-sns-subscription-arn"] == arn
        assert not any("before confirmation" in r[1] for r in _Hook.received)
    finally:
        server.shutdown()
