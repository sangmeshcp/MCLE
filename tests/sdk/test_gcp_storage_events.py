# verifies(L2): gcp/storage: notifications.insert, notifications.get, notifications.list, notifications.delete
import json
import time

import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage
from google.pubsub_v1.services.publisher import PublisherClient
from google.pubsub_v1.services.subscriber import SubscriberClient

from conftest import start


def gcs(url):
    return storage.Client(project="mcle-proj", credentials=AnonymousCredentials(), client_options={"api_endpoint": url})


def pull(sub, name, want):
    got = []
    deadline = time.time() + 5
    while len(got) < want and time.time() < deadline:
        msgs = sub.pull(request={"subscription": name, "max_messages": 10, "return_immediately": True},
                        timeout=10).received_messages
        if msgs:
            sub.acknowledge(request={"subscription": name, "ack_ids": [m.ack_id for m in msgs]})
            got += [m.message for m in msgs]
        else:
            time.sleep(0.05)
    return got


def test_notifications_publish_to_pubsub(mcle):
    kw = dict(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    pub, sub = PublisherClient(**kw), SubscriberClient(**kw)
    topic = pub.create_topic(name="projects/mcle-proj/topics/gcs-events").name
    all_ = sub.create_subscription(name="projects/mcle-proj/subscriptions/gcs-all", topic=topic).name

    client = gcs(mcle)
    bucket = client.create_bucket("gcs-notify")
    n = bucket.notification(topic_name="gcs-events", topic_project="mcle-proj", blob_name_prefix="in/",
                            custom_attributes={"team": "data"}, payload_format="JSON_API_V1",
                            event_types=["OBJECT_FINALIZE", "OBJECT_DELETE", "OBJECT_METADATA_UPDATE"])
    n.create()
    assert n.notification_id == "1" and n.topic_name == "gcs-events"
    assert [x.notification_id for x in bucket.list_notifications()] == ["1"]
    assert bucket.get_notification("1").custom_attributes == {"team": "data"}
    with pytest.raises(ex.BadRequest):
        bucket.notification(topic_name="t", event_types=["OBJECT_EXPLODE"]).create()

    blob = bucket.blob("in/a.json")
    blob.upload_from_string(b'{"x": 1}', content_type="application/json")
    bucket.blob("out/skip").upload_from_string(b"x")
    blob.upload_from_string(b'{"x": 2}')
    blob.metadata = {"k": "v"}
    blob.patch()
    blob.delete()

    msgs = pull(sub, all_, 5)
    # Delivery is asynchronous, so order by generation and event.
    rank = {"OBJECT_DELETE": 0, "OBJECT_FINALIZE": 1, "OBJECT_METADATA_UPDATE": 2}
    msgs.sort(key=lambda m: (int(m.attributes["objectGeneration"]), rank[m.attributes["eventType"]]))
    events = [m.attributes["eventType"] for m in msgs]
    assert events == ["OBJECT_DELETE", "OBJECT_FINALIZE", "OBJECT_DELETE", "OBJECT_FINALIZE", "OBJECT_METADATA_UPDATE"]
    assert {m.attributes["objectId"] for m in msgs} == {"in/a.json"}
    first = msgs[1]
    assert first.attributes["bucketId"] == "gcs-notify" and first.attributes["team"] == "data"
    assert first.attributes["payloadFormat"] == "JSON_API_V1"
    assert first.attributes["notificationConfig"] == "projects/_/buckets/gcs-notify/notificationConfigs/1"
    body = json.loads(first.data)
    assert body["kind"] == "storage#object" and body["name"] == "in/a.json" and body["size"] == "8"
    assert msgs[0].attributes["overwrittenByGeneration"] == msgs[3].attributes["objectGeneration"]
    assert msgs[3].attributes["overwroteGeneration"] == msgs[0].attributes["objectGeneration"]

    bucket.get_notification("1").delete()
    assert list(bucket.list_notifications()) == []
    with pytest.raises(ex.NotFound):
        bucket.get_notification("1")


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_lifecycle_rules(fixed):
    url = fixed
    client = gcs(url)
    bucket = client.bucket("gcs-aging")
    bucket.versioning_enabled = True
    bucket.add_lifecycle_delete_rule(age=2, matches_prefix=["tmp/"])
    bucket.add_lifecycle_delete_rule(number_of_newer_versions=2)
    bucket.add_lifecycle_delete_rule(days_since_noncurrent_time=1, is_live=False, matches_suffix=[".log"])
    bucket.create()
    assert len(list(client.get_bucket("gcs-aging").lifecycle_rules)) == 3

    bucket.blob("tmp/a").upload_from_string(b"1")
    for i in range(3):
        bucket.blob("keep/v").upload_from_string(str(i).encode())
    bucket.blob("x.log").upload_from_string(b"1")
    bucket.blob("x.log").upload_from_string(b"2")

    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 25 * 3600 * 1000})
    names = lambda **kw: sorted((b.name, b.generation) for b in client.list_blobs("gcs-aging", **kw))
    live = [n for n, _ in names()]
    assert live == ["keep/v", "tmp/a", "x.log"]
    versions = [n for n, _ in names(versions=True)]
    # keep/v keeps its live version and one noncurrent one; x.log's noncurrent version is gone.
    assert versions == ["keep/v", "keep/v", "tmp/a", "x.log"]

    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 24 * 3600 * 1000})
    assert [n for n, _ in names()] == ["keep/v", "x.log"]
    # The archived tmp/a is two days old too, so the next pass deletes it.
    assert [n for n, _ in names(versions=True)] == ["keep/v", "keep/v", "x.log"]
