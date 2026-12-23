import json
import threading
import time
import urllib.request

import pytest
from azure.eventhub import EventData, EventHubConsumerClient, EventHubProducerClient
from kafka import KafkaConsumer, KafkaProducer


@pytest.fixture(scope="module")
def ports(mcle):
    return json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))["ports"]


def conn_str(port):
    return (f"Endpoint=sb://localhost:{port};SharedAccessKeyName=RootManageSharedAccessKey;"
            "SharedAccessKey=mcle;UseDevelopmentEmulator=true")


def receive(cs, hub, want, **kw):
    """Receives until `want` events arrive or 10s pass."""
    got = []
    done = threading.Event()
    c = EventHubConsumerClient.from_connection_string(cs, consumer_group="$Default", eventhub_name=hub)

    def on_event(ctx, ev):
        if ev is not None:
            got.append(ev)
            if len(got) >= want:
                done.set()

    t = threading.Thread(target=c.receive, kwargs=dict(on_event=on_event, max_wait_time=1, **kw), daemon=True)
    t.start()
    done.wait(10)
    c.close()
    t.join(5)
    return got


def test_produce_consume_properties(ports):
    cs = conn_str(ports["amqp"])
    with EventHubProducerClient.from_connection_string(cs, eventhub_name="telemetry") as p:
        props = p.get_eventhub_properties()
        assert props["eventhub_name"] == "telemetry"
        assert props["partition_ids"] == ["0", "1", "2", "3"]
        b = p.create_batch(partition_id="1")
        for i in range(3):
            ev = EventData(f"e{i}")
            ev.properties = {"n": i, "kind": "test"}
            b.add(ev)
        p.send_batch(b)
        p.send_batch([EventData("keyed")], partition_key="device-7")
        pp = p.get_partition_properties("1")
        assert pp["last_enqueued_sequence_number"] >= 2
        assert pp["is_empty"] is False

    got = receive(cs, "telemetry", 3, partition_id="1", starting_position="-1")
    assert [e.body_as_str() for e in got[:3]] == ["e0", "e1", "e2"]
    assert got[0].properties[b"kind"] == b"test"
    assert [e.sequence_number for e in got[:3]] == [0, 1, 2]
    assert got[1].offset == "1"

    later = receive(cs, "telemetry", 2, partition_id="1", starting_position=got[0].sequence_number,
                    starting_position_inclusive=False)
    assert [e.body_as_str() for e in later] == ["e1", "e2"]


def test_kafka_interop(ports):
    cs = conn_str(ports["amqp"])
    bootstrap = f"127.0.0.1:{ports['kafka']}"
    with EventHubProducerClient.from_connection_string(cs, eventhub_name="bridge") as p:
        p.send_batch([EventData("from-amqp")], partition_id="0")

    c = KafkaConsumer(bootstrap_servers=bootstrap, auto_offset_reset="earliest", consumer_timeout_ms=3000)
    from kafka import TopicPartition
    c.assign([TopicPartition("bridge", 0)])
    c.seek_to_beginning()
    assert [m.value for m in c] == [b"from-amqp"]
    c.close()

    k = KafkaProducer(bootstrap_servers=bootstrap)
    k.send("bridge", value=b"from-kafka", headers=[("src", b"k")], partition=0).get(timeout=10)
    k.close()
    got = receive(cs, "bridge", 2, partition_id="0", starting_position="-1")
    assert [e.body_as_str() for e in got] == ["from-amqp", "from-kafka"]
    assert got[1].properties == {b"src": b"k"}


def test_arm_partition_count(mcle, ports):
    sub = "00000000-0000-0000-0000-000000000000"
    base = f"{mcle}/subscriptions/{sub}/resourceGroups/rg/providers/Microsoft.EventHub/namespaces/hubs-ns"
    for url, body in [(f"{base}?api-version=2024-01-01", {"location": "eastus"}),
                      (f"{base}/eventhubs/sized?api-version=2024-01-01", {"properties": {"partitionCount": 2}})]:
        req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                     headers={"Content-Type": "application/json", "Authorization": "Bearer x"})
        urllib.request.urlopen(req)
    with EventHubProducerClient.from_connection_string(conn_str(ports["amqp"]), eventhub_name="sized") as p:
        assert p.get_partition_ids() == ["0", "1"]
