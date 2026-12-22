# Predefined roles grant the permissions Google names, which are not the method names
# (docs/decisions/0049-gcp-permission-names.md).
# verifies(L2): gcp/pubsub: projects.subscriptions.pull, projects.subscriptions.acknowledge, projects.subscriptions.modifyAckDeadline
# verifies(L2): gcp/pubsub: projects.subscriptions.streamingPull, projects.topics.publish
import base64
import queue
from contextlib import contextmanager

import pytest
import requests
from google.api_core import exceptions as ex
from google.cloud import pubsub_v1

from conftest import start

P = "projects/perm"
TOPIC, SUB = f"{P}/topics/t", f"{P}/subscriptions/s"


@contextmanager
def enforced(role):
    """A topic and subscription, then `role` for every caller, under `--iam enforce`."""
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    try:
        requests.put(f"{url}/v1/{TOPIC}", json={}).raise_for_status()
        requests.put(f"{url}/v1/{SUB}", json={"topic": TOPIC}).raise_for_status()
        data = base64.b64encode(b"m").decode()
        requests.post(f"{url}/v1/{TOPIC}:publish", json={"messages": [{"data": data}] * 2}).raise_for_status()
        policy = {"policy": {"bindings": [{"role": role, "members": ["allUsers"]}]}}
        requests.post(f"{url}/v1/{P}:setIamPolicy", json=policy).raise_for_status()
        yield url
    finally:
        next(server, None)


def test_subscriber_role_consumes_over_rest_and_grpc(monkeypatch):
    with enforced("roles/pubsub.subscriber") as url:
        pulled = requests.post(f"{url}/v1/{SUB}:pull", json={"maxMessages": 1})
        assert pulled.status_code == 200, pulled.text
        ids = [pulled.json()["receivedMessages"][0]["ackId"]]
        for op, body in (("modifyAckDeadline", {"ackIds": ids, "ackDeadlineSeconds": 0}),
                         ("acknowledge", {"ackIds": ids})):
            r = requests.post(f"{url}/v1/{SUB}:{op}", json=body)
            assert r.status_code == 200, r.text
        assert requests.post(f"{url}/v1/{TOPIC}:publish", json={"messages": [{"data": "bQ=="}]}).status_code == 403

        monkeypatch.setenv("PUBSUB_EMULATOR_HOST", url.split("://")[1])
        with pubsub_v1.SubscriberClient() as subscriber:
            got = subscriber.pull(subscription=SUB, max_messages=1).received_messages
            subscriber.modify_ack_deadline(subscription=SUB, ack_ids=[got[0].ack_id], ack_deadline_seconds=0)
            received = queue.Queue()

            def callback(message):
                received.put(message.data)
                message.ack()

            future = subscriber.subscribe(SUB, callback=callback)
            assert received.get(timeout=15) == b"m"
            future.cancel()
            future.result(timeout=10)


def test_publisher_role_cannot_consume(monkeypatch):
    with enforced("roles/pubsub.publisher") as url:
        r = requests.post(f"{url}/v1/{SUB}:pull", json={"maxMessages": 1})
        assert r.status_code == 403, r.text
        monkeypatch.setenv("PUBSUB_EMULATOR_HOST", url.split("://")[1])
        publisher = pubsub_v1.PublisherClient()
        assert publisher.publish(TOPIC, b"ok").result(timeout=10)
        with pubsub_v1.SubscriberClient() as subscriber:
            with pytest.raises(ex.PermissionDenied):
                subscriber.pull(subscription=SUB, max_messages=1)
            with pytest.raises(ex.PermissionDenied):
                subscriber.subscribe(SUB, callback=lambda m: None).result(timeout=15)
        publisher.stop()


def test_unmodelled_role_is_named_in_the_denial():
    with enforced("roles/pubsub.schemaAdmin") as url:
        r = requests.post(f"{url}/v1/{SUB}:pull", json={"maxMessages": 1})
        assert r.status_code == 403, r.text
        request = r.headers["x-mcle-request-id"]
        explain = requests.get(f"{url}/_mcle/iam/explain", params={"request_id": request}).text
        assert "roles/pubsub.schemaAdmin is not modelled" in explain
