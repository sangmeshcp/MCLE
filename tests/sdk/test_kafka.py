import json
import threading
import time
import urllib.request

import pytest
from kafka import KafkaAdminClient, KafkaConsumer, KafkaProducer, TopicPartition
from kafka.admin import NewTopic


@pytest.fixture(scope="module")
def bootstrap(mcle):
    info = json.load(urllib.request.urlopen(f"{mcle}/_mcle/info"))
    return f"127.0.0.1:{info['ports']['kafka']}"


def test_produce_consume_groups(bootstrap):
    admin = KafkaAdminClient(bootstrap_servers=bootstrap, client_id="t")
    admin.create_topics([NewTopic("orders", num_partitions=3, replication_factor=1)])
    assert "orders" in admin.list_topics()

    p = KafkaProducer(bootstrap_servers=bootstrap)
    metas = [p.send("orders", key=f"k{i}".encode(), value=f"v{i}".encode(), headers=[("h", b"1")],
                    partition=i % 3).get(timeout=10) for i in range(9)]
    assert sorted({m.partition for m in metas}) == [0, 1, 2]
    assert [m.offset for m in metas if m.partition == 0] == [0, 1, 2]
    p.send("orders", key=b"tomb", value=None, partition=0).get(timeout=10)
    p.flush()
    p.close()

    c = KafkaConsumer("orders", bootstrap_servers=bootstrap, group_id="g1", auto_offset_reset="earliest",
                      enable_auto_commit=False, consumer_timeout_ms=3000)
    got = []
    for m in c:
        got.append(m)
        if len(got) == 10:
            break
    assert sorted(m.value or b"" for m in got)[1:] == [f"v{i}".encode() for i in range(9)]
    assert any(m.value is None and m.key == b"tomb" for m in got)
    assert all(m.headers == [("h", b"1")] for m in got if m.value)
    c.commit()
    committed = {tp.partition: c.committed(tp) for tp in c.assignment()}
    assert committed == {0: 4, 1: 3, 2: 3}
    c.close()

    c2 = KafkaConsumer("orders", bootstrap_servers=bootstrap, group_id="g1", auto_offset_reset="earliest",
                       consumer_timeout_ms=1500)
    p = KafkaProducer(bootstrap_servers=bootstrap)
    p.send("orders", value=b"late", partition=1).get(timeout=10)
    p.close()
    assert [m.value for m in c2] == [b"late"]
    c2.close()

    list_groups = getattr(admin, "list_groups", None) or admin.list_consumer_groups
    assert "g1" in str(list_groups())
    admin.delete_topics(["orders"])
    assert "orders" not in admin.list_topics()
    admin.close()


def test_offsets_by_time_and_auto_create(bootstrap):
    p = KafkaProducer(bootstrap_servers=bootstrap)
    t0 = int(time.time() * 1000)
    p.send("auto-made", value=b"a", timestamp_ms=t0 - 60_000).get(timeout=10)
    p.send("auto-made", value=b"b", timestamp_ms=t0).get(timeout=10)
    p.close()
    c = KafkaConsumer(bootstrap_servers=bootstrap)
    tp = TopicPartition("auto-made", 0)
    assert c.beginning_offsets([tp]) == {tp: 0}
    assert c.end_offsets([tp]) == {tp: 2}
    assert c.offsets_for_times({tp: t0 - 1000})[tp].offset == 1
    c.assign([tp])
    c.seek(tp, 1)
    recs = c.poll(timeout_ms=3000)
    assert [r.value for r in recs[tp]] == [b"b"]
    c.close()


def test_rebalance_two_members(bootstrap):
    admin = KafkaAdminClient(bootstrap_servers=bootstrap)
    admin.create_topics([NewTopic("split", num_partitions=4, replication_factor=1)])
    admin.close()
    stop = threading.Event()
    consumers = []

    def run():
        c = KafkaConsumer(bootstrap_servers=bootstrap, group_id="g2", heartbeat_interval_ms=200)
        # Load the topic's metadata before joining, or a leader can assign before it has any.
        assert c.partitions_for_topic("split") == {0, 1, 2, 3}
        c.subscribe(["split"])
        consumers.append(c)
        while not stop.is_set():
            c.poll(timeout_ms=100)
        c.close()

    threads = [threading.Thread(target=run) for _ in range(2)]
    threads[0].start()
    deadline = time.time() + 10
    while time.time() < deadline and not (consumers and len(consumers[0].assignment()) == 4):
        time.sleep(0.05)
    threads[1].start()
    while time.time() < deadline + 10 and not (
            len(consumers) == 2 and all(len(c.assignment()) == 2 for c in consumers)):
        time.sleep(0.05)
    sizes = [len(c.assignment()) for c in consumers]
    parts = {tp.partition for c in consumers for tp in c.assignment()}
    stop.set()
    for t in threads:
        t.join(10)
    assert sizes == [2, 2] and parts == {0, 1, 2, 3}


def test_confluent_client_and_sasl_plain(bootstrap, sandbox):
    from confluent_kafka import Consumer, Producer
    from confluent_kafka.admin import AdminClient

    _, sb = sandbox
    conf = {"bootstrap.servers": bootstrap, "security.protocol": "SASL_PLAINTEXT", "sasl.mechanism": "PLAIN",
            "sasl.username": sb["access_key"], "sasl.password": "x"}
    p = Producer(conf)
    for i in range(3):
        p.produce("sbx-topic", key=b"k", value=f"m{i}".encode())
    assert p.flush(10) == 0
    c = Consumer({**conf, "group.id": "cg", "auto.offset.reset": "earliest"})
    c.subscribe(["sbx-topic"])
    out = []
    deadline = time.time() + 15
    while len(out) < 3 and time.time() < deadline:
        m = c.poll(0.5)
        if m is not None and m.error() is None:
            out.append(m.value())
    c.close()
    assert out == [b"m0", b"m1", b"m2"]
    # The topic lives in the sandbox named by the access key, not the default one.
    default = AdminClient({"bootstrap.servers": bootstrap}).list_topics(timeout=10).topics
    assert "sbx-topic" not in default


def test_sasl_ssl_event_hubs_style(bootstrap, mcle_https):
    from confluent_kafka import Consumer, Producer

    _, bundle = mcle_https
    conf = {"bootstrap.servers": bootstrap, "security.protocol": "SASL_SSL", "sasl.mechanism": "PLAIN",
            "sasl.username": "$ConnectionString",
            "sasl.password": "Endpoint=sb://ns.servicebus.windows.net/;SharedAccessKeyName=k;SharedAccessKey=x",
            "ssl.ca.location": bundle}
    p = Producer(conf)
    p.produce("hub1", value=b"over-tls")
    assert p.flush(10) == 0
    c = Consumer({**conf, "group.id": "$Default", "auto.offset.reset": "earliest"})
    c.subscribe(["hub1"])
    deadline = time.time() + 15
    got = None
    while got is None and time.time() < deadline:
        m = c.poll(0.5)
        if m is not None and m.error() is None:
            got = m.value()
    c.close()
    assert got == b"over-tls"
