import datetime
import json
import urllib.request

import pytest
from azure.servicebus import ServiceBusClient, ServiceBusMessage, ServiceBusReceiveMode, ServiceBusSubQueue


@pytest.fixture(scope="module")
def client(mcle):
    port = json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))["ports"]["amqp"]
    cs = (f"Endpoint=sb://localhost:{port};SharedAccessKeyName=RootManageSharedAccessKey;"
          "SharedAccessKey=mcle;UseDevelopmentEmulator=true")
    with ServiceBusClient.from_connection_string(cs) as c:
        yield c


def arm_put(mcle, path, body):
    sub = "00000000-0000-0000-0000-000000000000"
    url = (f"{mcle}/subscriptions/{sub}/resourceGroups/rg/providers/Microsoft.ServiceBus/namespaces/ns"
           f"{path}?api-version=2021-11-01")
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json", "Authorization": "Bearer x"})
    urllib.request.urlopen(req)


def test_queue_peek_lock(client):
    with client.get_queue_sender("orders") as s:
        s.send_messages([ServiceBusMessage(f"m{i}", application_properties={"i": i}, subject="order")
                         for i in range(3)])
    with client.get_queue_receiver("orders", max_wait_time=2) as r:
        got = r.receive_messages(max_message_count=3, max_wait_time=5)
        assert [str(m) for m in got] == ["m0", "m1", "m2"]
        assert [m.sequence_number for m in got] == [1, 2, 3]
        assert [m.delivery_count for m in got] == [0, 0, 0]
        assert got[0].application_properties[b"i"] == 0
        assert got[0].subject == "order"
        assert got[0].locked_until_utc > datetime.datetime.now(datetime.timezone.utc)
        before = got[1].locked_until_utc
        r.renew_message_lock(got[1])
        assert got[1].locked_until_utc >= before

        r.complete_message(got[0])
        r.abandon_message(got[1])
        r.dead_letter_message(got[2], reason="bad", error_description="nope")

        assert [str(m) for m in r.peek_messages(5, sequence_number=1)] == ["m1"]
        again = r.receive_messages(max_message_count=5, max_wait_time=3)
        assert [(str(m), m.delivery_count) for m in again] == [("m1", 1)]
        r.complete_message(again[0])
        assert r.receive_messages(max_message_count=1, max_wait_time=1) == []

    with client.get_queue_receiver("orders", sub_queue=ServiceBusSubQueue.DEAD_LETTER, max_wait_time=2) as d:
        dl = d.receive_messages(max_message_count=5, max_wait_time=3)
        assert [(str(m), m.dead_letter_reason, m.dead_letter_error_description) for m in dl] == [
            ("m2", "bad", "nope")]
        d.complete_message(dl[0])


def test_receive_and_delete_and_schedule(client):
    with client.get_queue_sender("jobs") as s:
        s.send_messages(ServiceBusMessage("now"))
        later = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=2)
        seqs = s.schedule_messages([ServiceBusMessage("later"), ServiceBusMessage("never")], later)
        assert len(seqs) == 2
        s.cancel_scheduled_messages(seqs[1])
    with client.get_queue_receiver("jobs", receive_mode=ServiceBusReceiveMode.RECEIVE_AND_DELETE,
                                   max_wait_time=2) as r:
        assert [str(m) for m in r.receive_messages(max_message_count=5, max_wait_time=1)] == ["now"]
        got = r.receive_messages(max_message_count=5, max_wait_time=5)
        assert [str(m) for m in got] == ["later"]
        assert r.receive_messages(max_message_count=5, max_wait_time=3) == []


def test_topic_subscriptions(mcle, client):
    arm_put(mcle, "", {"location": "eastus"})
    arm_put(mcle, "/topics/events", {})
    for sub in ("audit", "billing"):
        arm_put(mcle, f"/topics/events/subscriptions/{sub}", {"properties": {"maxDeliveryCount": 2}})
    with client.get_topic_sender("events") as s:
        s.send_messages(ServiceBusMessage("created"))
    for sub in ("audit", "billing"):
        with client.get_subscription_receiver("events", sub, max_wait_time=2) as r:
            got = r.receive_messages(max_message_count=5, max_wait_time=3)
            assert [str(m) for m in got] == ["created"]
            if sub == "audit":
                r.complete_message(got[0])
            else:
                r.abandon_message(got[0])
    with client.get_subscription_receiver("events", "billing", max_wait_time=2) as r:
        again = r.receive_messages(max_message_count=5, max_wait_time=3)
        assert [m.delivery_count for m in again] == [1]
        r.abandon_message(again[0])
    with client.get_subscription_receiver("events", "billing", sub_queue=ServiceBusSubQueue.DEAD_LETTER,
                                          max_wait_time=2) as d:
        assert [str(m) for m in d.receive_messages(max_message_count=5, max_wait_time=3)] == ["created"]
