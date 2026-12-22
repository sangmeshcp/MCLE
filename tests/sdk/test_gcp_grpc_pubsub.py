# The default Pub/Sub client, which PUBSUB_EMULATOR_HOST switches to plaintext gRPC (RFC 0008).
# verifies(L2): gcp/pubsub: projects.topics.create, projects.topics.get, projects.topics.list, projects.topics.patch, projects.topics.delete
# verifies(L2): gcp/pubsub: projects.subscriptions.create, projects.subscriptions.get, projects.subscriptions.delete
# verifies(L2): gcp/pubsub: projects.topics.publish, projects.subscriptions.pull, projects.subscriptions.acknowledge, projects.subscriptions.modifyAckDeadline
# verifies(L2): gcp/pubsub: projects.subscriptions.streamingPull
import queue
import threading
import time

import pytest
import requests
from google.api_core import exceptions as ex
from google.cloud import pubsub_v1
from google.protobuf import field_mask_pb2

from conftest import start

P = "projects/grpc-ps"


@pytest.fixture
def emulator(mcle, monkeypatch):
    monkeypatch.setenv("PUBSUB_EMULATOR_HOST", mcle.split("://")[1])
    return mcle


@pytest.fixture
def clients(emulator):
    publisher = pubsub_v1.PublisherClient()
    with pubsub_v1.SubscriberClient() as subscriber:
        yield publisher, subscriber
    publisher.stop()


def make(publisher, subscriber, name, **sub):
    topic, subscription = f"{P}/topics/{name}", f"{P}/subscriptions/{name}"
    publisher.create_topic(name=topic)
    subscriber.create_subscription(request={"name": subscription, "topic": topic, **sub})
    return topic, subscription


def rest_publish(url, topic, data):
    r = requests.post(f"{url}/v1/{topic}:publish", json={"messages": [{"data": data}]})
    r.raise_for_status()


def requests_of(url, op):
    return requests.get(f"{url}/_mcle/requests", params={"service": "pubsub", "op": op, "limit": 100}).json()


def test_admin_publish_and_pull_share_state_with_rest(clients, emulator):
    publisher, subscriber = clients
    topic, sub = make(publisher, subscriber, "unary", ack_deadline_seconds=30)
    with pytest.raises(ex.AlreadyExists):
        publisher.create_topic(name=topic)
    assert publisher.get_topic(topic=topic).name == topic
    assert topic in [t.name for t in publisher.list_topics(project=P)]
    publisher.update_topic(topic={"name": topic, "labels": {"a": "b"}},
                           update_mask=field_mask_pb2.FieldMask(paths=["labels"]))
    assert publisher.get_topic(topic=topic).labels["a"] == "b"
    assert subscriber.get_subscription(subscription=sub).ack_deadline_seconds == 30

    assert publisher.publish(topic, b"from grpc", k="v").result(timeout=10)
    got = requests.post(f"{emulator}/v1/{sub}:pull", json={"maxMessages": 1}).json()["receivedMessages"][0]
    assert got["message"]["attributes"] == {"k": "v"}

    rest_publish(emulator, topic, "ZnJvbSByZXN0")
    pulled = subscriber.pull(subscription=sub, max_messages=5).received_messages
    assert [m.message.data for m in pulled] == [b"from rest"] and pulled[0].message.publish_time
    ids = [m.ack_id for m in pulled]
    subscriber.modify_ack_deadline(subscription=sub, ack_ids=ids, ack_deadline_seconds=0)
    again = subscriber.pull(subscription=sub, max_messages=5).received_messages
    assert [m.message.data for m in again] == [b"from rest"]
    subscriber.acknowledge(subscription=sub, ack_ids=[m.ack_id for m in again])
    assert not subscriber.pull(request={"subscription": sub, "max_messages": 5, "return_immediately": True}).received_messages

    subscriber.delete_subscription(subscription=sub)
    publisher.delete_topic(topic=topic)
    with pytest.raises(ex.NotFound):
        publisher.get_topic(topic=topic)


def test_streaming_pull_callback_receives_and_acks_once(clients, emulator):
    publisher, subscriber = clients
    topic, sub = make(publisher, subscriber, "stream")
    got = queue.Queue()

    def callback(message):
        got.put(message.data)
        message.ack()

    future = subscriber.subscribe(sub, callback=callback)
    try:
        for i in range(20):
            publisher.publish(topic, str(i).encode()).result(timeout=10)
        rest_publish(emulator, topic, "cmVzdA==")
        seen = sorted(got.get(timeout=20) for _ in range(21))
        assert seen == sorted([str(i).encode() for i in range(20)] + [b"rest"])
        with pytest.raises(queue.Empty):  # no redelivery
            got.get(timeout=1)
    finally:
        future.cancel()
        future.result(timeout=10)
    def stored():  # leased or not
        rows = requests.get(f"{emulator}/_mcle/messages", params={"service": "pubsub", "name": "stream"}).json()
        return rows

    deadline = time.time() + 5
    while stored():
        assert time.time() < deadline, stored()
        time.sleep(0.05)
    deadline = time.time() + 5
    while not requests_of(emulator, "projects.subscriptions.streamingPull"):
        assert time.time() < deadline
        time.sleep(0.05)
    assert [r["outcome"] for r in requests_of(emulator, "projects.subscriptions.streamingPull")] == ["ok"]


def test_streaming_pull_flow_control_and_nack(clients, emulator):
    publisher, subscriber = clients
    topic, sub = make(publisher, subscriber, "flow")
    for i in range(6):
        publisher.publish(topic, str(i).encode()).result(timeout=10)
    held, lock = [], threading.Lock()
    nacked = threading.Event()

    def callback(message):
        with lock:
            held.append(message)

    future = subscriber.subscribe(sub, callback=callback, flow_control=pubsub_v1.types.FlowControl(max_messages=2))
    try:
        def wait(n):
            deadline = time.time() + 15
            while True:
                with lock:
                    if len(held) >= n:
                        return
                assert time.time() < deadline, len(held)
                time.sleep(0.05)

        wait(2)
        time.sleep(0.5)
        assert len(held) == 2
        first = held[0]
        first.nack()
        nacked.set()
        wait(3)
        for m in held[1:]:
            m.ack()
        acked = 1 + len(held[1:])
        deadline = time.time() + 20
        seen = set(m.data for m in held[1:])
        while len(seen) < 6:
            assert time.time() < deadline, seen
            time.sleep(0.05)
            with lock:
                for m in held[acked:]:
                    m.ack()
                    seen.add(m.data)
                    acked += 1
    finally:
        future.cancel()
        future.result(timeout=10)


def test_streaming_pull_errors_and_faults(clients, emulator):
    publisher, subscriber = clients
    with pytest.raises(ex.NotFound):
        subscriber.subscribe(f"{P}/subscriptions/absent", callback=lambda m: None).result(timeout=15)
    topic, sub = make(publisher, subscriber, "faulty")
    rule = {"cloud": "gcp", "op": "projects.subscriptions.streamingPull", "resource": sub,
            "error": {"code": "PERMISSION_DENIED", "status": 403, "message": "injected"}, "times": 1}
    requests.post(f"{emulator}/_mcle/faults", json=rule).raise_for_status()
    with pytest.raises(ex.PermissionDenied, match="injected"):
        subscriber.subscribe(sub, callback=lambda m: None).result(timeout=15)


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_streaming_pull_is_authorized(enforced, monkeypatch):
    monkeypatch.setenv("PUBSUB_EMULATOR_HOST", enforced.split("://")[1])
    publisher = pubsub_v1.PublisherClient()
    with pubsub_v1.SubscriberClient() as subscriber:
        _, sub = make(publisher, subscriber, "guarded")
        policy = subscriber.get_iam_policy(request={"resource": sub})
        policy.bindings.add(role="roles/pubsub.admin", members=["user:owner@example.com"])
        subscriber.set_iam_policy(request={"resource": sub, "policy": policy})
        with pytest.raises(ex.PermissionDenied):
            subscriber.subscribe(sub, callback=lambda m: None).result(timeout=15)
    publisher.stop()
