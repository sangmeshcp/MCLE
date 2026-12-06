# verifies(L2): gcp/pubsub: projects.topics.publish, projects.subscriptions.pull, projects.subscriptions.acknowledge
# verifies(L2): gcp/pubsub: projects.subscriptions.modifyAckDeadline, projects.subscriptions.modifyPushConfig
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.services.subscriber import SubscriberClient


@pytest.fixture
def clients(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    return PublisherClient(**kw), SubscriberClient(**kw)


def pull(sub, name, n=10):
    return sub.pull(request={"subscription": name, "max_messages": n, "return_immediately": True}, timeout=10).received_messages


def test_publish_pull_ack_and_filters(clients):
    pub, sub = clients
    topic = pub.create_topic(name="projects/ps/topics/orders").name
    all_ = sub.create_subscription(name="projects/ps/subscriptions/all", topic=topic, ack_deadline_seconds=1).name
    eu = sub.create_subscription(request={"name": "projects/ps/subscriptions/eu", "topic": topic,
                                          "filter": 'hasPrefix(attributes.region, "eu-") AND NOT attributes:test'}).name
    ids = pub.publish(topic=topic, messages=[
        {"data": b"one", "attributes": {"region": "eu-west"}},
        {"data": b"two", "attributes": {"region": "us-east"}},
        {"data": b"three", "attributes": {"region": "eu-north", "test": "1"}},
    ]).message_ids
    assert len(set(ids)) == 3 and all(i.isdigit() for i in ids)

    got = pull(sub, all_)
    assert sorted(m.message.data for m in got) == [b"one", b"three", b"two"]
    first = next(m for m in got if m.message.data == b"one")
    assert first.message.message_id == ids[0] and first.message.attributes["region"] == "eu-west"
    assert first.message.publish_time.year >= 2024
    assert pull(sub, all_) == []
    sub.acknowledge(subscription=all_, ack_ids=[m.ack_id for m in got if m.message.data != b"one"])
    time.sleep(1.2)
    again = pull(sub, all_)
    assert [m.message.data for m in again] == [b"one"]
    sub.modify_ack_deadline(subscription=all_, ack_ids=[again[0].ack_id], ack_deadline_seconds=0)
    assert [m.message.data for m in pull(sub, all_)] == [b"one"]

    assert [m.message.data for m in pull(sub, eu)] == [b"one"]

    with pytest.raises(ex.NotFound):
        pub.publish(topic="projects/ps/topics/missing", messages=[{"data": b"x"}])
    with pytest.raises(ex.NotFound):
        sub.create_subscription(name="projects/ps/subscriptions/x", topic="projects/ps/topics/missing")
    with pytest.raises(ex.BadRequest):
        sub.create_subscription(request={"name": "projects/ps/subscriptions/bad", "topic": topic, "filter": "region = 1"})


def test_ordering_and_dead_letters(clients):
    pub, sub = clients
    topic = pub.create_topic(name="projects/ps/topics/ordered").name
    dead = pub.create_topic(name="projects/ps/topics/dead").name
    dead_sub = sub.create_subscription(name="projects/ps/subscriptions/dead", topic=dead).name
    s = sub.create_subscription(request={
        "name": "projects/ps/subscriptions/ordered", "topic": topic, "enable_message_ordering": True,
        "ack_deadline_seconds": 10,
        "dead_letter_policy": {"dead_letter_topic": dead, "max_delivery_attempts": 5}}).name
    pub.publish(topic=topic, messages=[{"data": b"a1", "ordering_key": "a"}, {"data": b"a2", "ordering_key": "a"},
                                       {"data": b"b1", "ordering_key": "b"}])
    got = pull(sub, s)
    data = [m.message.data for m in got]
    assert sorted(data) == [b"a1", b"a2", b"b1"] and data.index(b"a1") < data.index(b"a2")
    assert all(m.delivery_attempt == 1 for m in got)
    assert pull(sub, s) == []
    sub.acknowledge(subscription=s, ack_ids=[m.ack_id for m in got if m.message.data != b"a2"])
    a2 = next(m for m in got if m.message.data == b"a2")
    sub.modify_ack_deadline(subscription=s, ack_ids=[a2.ack_id], ack_deadline_seconds=0)

    for _ in range(4):
        (m,) = pull(sub, s)
        sub.modify_ack_deadline(subscription=s, ack_ids=[m.ack_id], ack_deadline_seconds=0)
    assert m.delivery_attempt == 5
    assert pull(sub, s) == []
    assert [m.message.data for m in pull(sub, dead_sub)] == [b"a2"]


def test_push_subscription(clients):
    pub, sub = clients
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    topic = pub.create_topic(name="projects/ps/topics/hooks").name
    s = sub.create_subscription(name="projects/ps/subscriptions/hook", topic=topic).name
    sub.modify_push_config(subscription=s, push_config={"push_endpoint": f"http://127.0.0.1:{srv.server_port}/"})
    (mid,) = pub.publish(topic=topic, messages=[{"data": b"hi", "attributes": {"k": "v"}}]).message_ids
    for _ in range(100):
        if seen:
            break
        time.sleep(0.05)
    srv.shutdown()
    assert seen[0]["subscription"] == s
    assert seen[0]["message"]["messageId"] == mid and seen[0]["message"]["attributes"] == {"k": "v"}
    assert seen[0]["message"]["data"] == "aGk="
    assert sub.get_subscription(subscription=s).push_config.push_endpoint.startswith("http://127.0.0.1")
