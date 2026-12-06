# verifies(L2): azure/eventgrid: SystemTopics_CreateOrUpdate, SystemTopics_Get, SystemTopics_Update, SystemTopics_Delete, SystemTopics_ListByResourceGroup, SystemTopics_ListBySubscription
# verifies(L2): azure/eventgrid: SystemTopicEventSubscriptions_CreateOrUpdate, SystemTopicEventSubscriptions_Get, SystemTopicEventSubscriptions_Update, SystemTopicEventSubscriptions_Delete, SystemTopicEventSubscriptions_ListBySystemTopic, SystemTopicEventSubscriptions_GetFullUrl, SystemTopicEventSubscriptions_GetDeliveryAttributes
# verifies(L2): azure/storage: ManagementPolicies_CreateOrUpdate, ManagementPolicies_Get, ManagementPolicies_Delete
import base64
import json
import time
import urllib.error
import urllib.request

import pytest
import requests
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.eventgrid import EventGridManagementClient
from azure.mgmt.eventgrid import models as m
from azure.storage.blob import BlobServiceClient, ContentSettings
from azure.storage.queue import QueueServiceClient

from conftest import start

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()
AUTH = {"Content-Type": "application/json", "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = AUTH["Authorization"]


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def arm(url, method="PUT", body=None):
    req = urllib.request.Request(url, data=json.dumps(body).encode() if body is not None else None,
                                 method=method, headers=AUTH)
    raw = urllib.request.urlopen(req).read()
    return json.loads(raw) if raw else None


def account(url, rg, name, versioning=False):
    base = f"{url}/subscriptions/{SUB}/resourceGroups/{rg}"
    arm(f"{base}?api-version=2021-04-01", body={"location": "eastus"})
    acct = f"{base}/providers/Microsoft.Storage/storageAccounts/{name}"
    arm(f"{acct}?api-version=2023-05-01",
        body={"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}})
    if versioning:
        arm(f"{acct}/blobServices/default?api-version=2023-05-01", body={"properties": {"isVersioningEnabled": True}})
    arm(f"{acct}/blobServices/default/containers/data?api-version=2023-05-01", body={"properties": {}})
    blobs = BlobServiceClient(f"http://{name}.blob.core.windows.net",
                              credential={"account_name": name, "account_key": KEY}, proxies={"http": url})
    return acct, blobs.get_container_client("data")


def test_blob_events_reach_system_topic_subscriptions(mcle):
    acct, c = account(mcle, "rg-ev", "evacct")
    acct_id = acct[len(mcle):]
    qs = QueueServiceClient("http://evacct.queue.core.windows.net",
                            credential={"account_name": "evacct", "account_key": KEY}, proxies={"http": mcle})
    q = qs.create_queue("blob-events")
    ce = qs.create_queue("blob-cloudevents")

    eg = EventGridManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    st = eg.system_topics.begin_create_or_update("rg-ev", "evacct-topic", {
        "location": "eastus", "source": acct_id, "topic_type": "Microsoft.Storage.StorageAccounts"}).result()
    assert st.provisioning_state == "Succeeded" and st.topic_type == "Microsoft.Storage.StorageAccounts"
    assert [t.name for t in eg.system_topics.list_by_resource_group("rg-ev")] == ["evacct-topic"]
    dest = m.StorageQueueEventSubscriptionDestination(resource_id=acct_id, queue_name="blob-events")
    eg.system_topic_event_subscriptions.begin_create_or_update("rg-ev", "evacct-topic", "created", {
        "destination": dest,
        "filter": {"included_event_types": ["Microsoft.Storage.BlobCreated", "Microsoft.Storage.BlobDeleted"],
                   "subject_begins_with": "/blobServices/default/containers/data/blobs/in/"},
    }).result()
    eg.system_topic_event_subscriptions.begin_create_or_update("rg-ev", "evacct-topic", "ce", {
        "destination": m.StorageQueueEventSubscriptionDestination(resource_id=acct_id, queue_name="blob-cloudevents"),
        "event_delivery_schema": "CloudEventSchemaV1_0",
        "filter": {"included_event_types": ["Microsoft.Storage.BlobDeleted"]},
    }).result()
    subs = eg.system_topic_event_subscriptions
    assert sorted(s.name for s in subs.list_by_system_topic("rg-ev", "evacct-topic")) == ["ce", "created"]
    assert subs.get("rg-ev", "evacct-topic", "created").filter.subject_begins_with.endswith("/blobs/in/")
    assert subs.get_delivery_attributes("rg-ev", "evacct-topic", "created").value == []
    subs.begin_update("rg-ev", "evacct-topic", "ce", {"labels": ["audit"]}).result()
    assert subs.get("rg-ev", "evacct-topic", "ce").labels == ["audit"]
    eg.system_topics.begin_update("rg-ev", "evacct-topic", {"tags": {"env": "dev"}}).result()
    assert eg.system_topics.get("rg-ev", "evacct-topic").tags == {"env": "dev"}
    assert "evacct-topic" in [t.name for t in eg.system_topics.list_by_subscription()]

    b = c.get_blob_client("in/a.json")
    b.upload_blob(b'{"x":1}', content_settings=ContentSettings(content_type="application/json"))
    c.get_blob_client("out/skip").upload_blob(b"x")
    b.delete_blob()

    got = []
    end = time.time() + 5
    while len(got) < 2 and time.time() < end:
        got += [json.loads(msg.content) for msg in q.receive_messages(max_messages=10)]
        time.sleep(0.05)
    got.sort(key=lambda e: e["eventType"])
    assert [e["eventType"] for e in got] == ["Microsoft.Storage.BlobCreated", "Microsoft.Storage.BlobDeleted"]
    created, deleted = got
    assert created["topic"] == acct_id
    assert created["subject"] == "/blobServices/default/containers/data/blobs/in/a.json"
    assert created["data"]["api"] == "PutBlob" and created["data"]["contentLength"] == 7
    assert created["data"]["contentType"] == "application/json"
    assert created["data"]["url"] == "https://evacct.blob.core.windows.net/data/in/a.json"
    assert deleted["data"]["api"] == "DeleteBlob" and "contentLength" not in deleted["data"]

    clouds = [json.loads(msg.content) for msg in ce.receive_messages(max_messages=10)]
    assert [e["type"] for e in clouds] == ["Microsoft.Storage.BlobDeleted"]
    assert clouds[0]["source"] == acct_id and clouds[0]["specversion"] == "1.0"

    eg.system_topic_event_subscriptions.begin_delete("rg-ev", "evacct-topic", "created").result()
    eg.system_topics.begin_delete("rg-ev", "evacct-topic").result()
    assert list(eg.system_topics.list_by_resource_group("rg-ev")) == []


@pytest.fixture(scope="module")
def fixed():
    yield from start({"MCLE_CLOCK": "fixed:2026-01-01T10:00:00Z"})


def test_management_policy_deletes_aged_blobs(fixed):
    url = fixed
    acct, c = account(url, "rg-lc", "lcacct", versioning=True)
    policy = f"{acct}/managementPolicies/default?api-version=2023-05-01"
    body = {"properties": {"policy": {"rules": [
        {"enabled": True, "name": "tmp", "type": "Lifecycle", "definition": {
            "filters": {"blobTypes": ["blockBlob"], "prefixMatch": ["data/tmp/"]},
            "actions": {"baseBlob": {"delete": {"daysAfterModificationGreaterThan": 1}}}}},
        {"enabled": True, "name": "versions", "type": "Lifecycle", "definition": {
            "filters": {"blobTypes": ["blockBlob"]},
            "actions": {"version": {"delete": {"daysAfterCreationGreaterThan": 2}}}}},
        {"enabled": False, "name": "off", "type": "Lifecycle", "definition": {
            "filters": {"blobTypes": ["blockBlob"]},
            "actions": {"baseBlob": {"delete": {"daysAfterModificationGreaterThan": 0}}}}},
    ]}}}
    arm(policy, body=body)
    got = arm(policy, method="GET")
    assert [r["name"] for r in got["properties"]["policy"]["rules"]] == ["tmp", "versions", "off"]

    c.get_blob_client("tmp/a").upload_blob(b"1")
    c.get_blob_client("keep/v").upload_blob(b"1")
    c.get_blob_client("keep/v").upload_blob(b"2", overwrite=True)

    live = lambda: sorted(b.name for b in c.list_blobs())
    versions = lambda: sorted(b.name for b in c.list_blobs(include=["versions"]))

    # Exactly one day old is not "greater than" one day.
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 24 * 3600 * 1000})
    assert live() == ["keep/v", "tmp/a"]
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 3600 * 1000})
    assert live() == ["keep/v"]
    # The deleted tmp/a and the old keep/v are previous versions now.
    assert versions() == ["keep/v", "keep/v", "tmp/a"]
    # Versions age from when they were written: both are exactly two days old here.
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 23 * 3600 * 1000})
    assert versions() == ["keep/v", "keep/v", "tmp/a"]
    requests.post(f"{url}/_mcle/clock/advance", json={"ms": 60 * 1000})
    assert versions() == ["keep/v"]

    arm(policy, method="DELETE")
    with pytest.raises(urllib.error.HTTPError) as e:
        arm(policy, method="GET")
    assert e.value.code == 404
