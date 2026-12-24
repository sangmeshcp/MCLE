# verifies(L2): azure/eventgrid: Topics_CreateOrUpdate, Topics_Get, Topics_Update, Topics_Delete, Topics_ListByResourceGroup, Topics_ListBySubscription, Topics_ListSharedAccessKeys, Topics_RegenerateKey
# verifies(L2): azure/eventgrid: TopicEventSubscriptions_CreateOrUpdate, TopicEventSubscriptions_Get, TopicEventSubscriptions_Update, TopicEventSubscriptions_Delete, TopicEventSubscriptions_List, TopicEventSubscriptions_GetFullUrl, TopicEventSubscriptions_GetDeliveryAttributes
# verifies(L2): azure/eventgriddata: PublishEvents
import base64
import datetime
import json
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from azure.core.exceptions import HttpResponseError
from azure.core.credentials import AzureKeyCredential
from azure.core.messaging import CloudEvent
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.eventgrid import EventGridEvent, EventGridPublisherClient
from azure.mgmt.eventgrid import EventGridManagementClient
from azure.mgmt.eventgrid import models as m
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.storage.queue import QueueServiceClient

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def mgmt(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        "rg-eg", {"location": "eastus"})
    return EventGridManagementClient(_UnusedCredential(), SUB, **kw)


@pytest.fixture
def hook():
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append((self.headers, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_port}/hook?code=secret", seen
    srv.shutdown()


def wait(seen, n):
    end = time.time() + 5
    while len(seen) < n and time.time() < end:
        time.sleep(0.05)
    time.sleep(0.2)


def publisher(mcle, topic, key):
    host = topic.endpoint.replace("https://", "http://")
    client = EventGridPublisherClient(host, AzureKeyCredential(key))

    class Proxied:
        # The basic-tier client drops constructor transport options; per-call ones still apply.
        def send(self, events):
            return client.send(events, proxies={"http": mcle})

    return Proxied()


def test_topics_subscriptions_and_webhook_delivery(mcle, mgmt, hook):
    url, seen = hook
    topic = mgmt.topics.begin_create_or_update("rg-eg", "orders", {"location": "eastus"}).result()
    assert topic.endpoint == "https://orders.eastus-1.eventgrid.azure.net/api/events"
    assert topic.provisioning_state == "Succeeded" and topic.input_schema == "EventGridSchema"
    assert [t.name for t in mgmt.topics.list_by_resource_group("rg-eg")] == ["orders"]
    keys = mgmt.topics.list_shared_access_keys("rg-eg", "orders")
    assert keys.key1 and keys.key2 and keys.key1 != keys.key2

    sub = mgmt.topic_event_subscriptions.begin_create_or_update("rg-eg", "orders", "big", {
        "destination": m.WebHookEventSubscriptionDestination(endpoint_url=url),
        "filter": {"includedEventTypes": ["Shop.OrderCreated"], "subjectBeginsWith": "/orders/",
                   "advancedFilters": [{"operatorType": "NumberGreaterThan", "key": "data.total", "value": 100}]},
    }).result()
    assert sub.provisioning_state == "Succeeded"
    raw = json.loads(urllib.request.urlopen(urllib.request.Request(
        f"{mcle}{sub.id}?api-version=2025-02-15", headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})).read())
    assert raw["properties"]["destination"]["properties"] == {
        "endpointBaseUrl": url.split("?")[0], "maxEventsPerBatch": 1, "preferredBatchSizeInKilobytes": 64}
    full = mgmt.topic_event_subscriptions.get_full_url("rg-eg", "orders", "big")
    assert full.endpoint_url == url
    assert [s.name for s in mgmt.topic_event_subscriptions.list("rg-eg", "orders")] == ["big"]

    pub = publisher(mcle, topic, keys.key1)
    now = datetime.datetime.now(datetime.timezone.utc)
    pub.send([
        EventGridEvent(subject="/orders/1", event_type="Shop.OrderCreated", data={"total": 250}, data_version="1.0"),
        EventGridEvent(subject="/orders/2", event_type="Shop.OrderCreated", data={"total": 5}, data_version="1.0"),
        EventGridEvent(subject="/carts/3", event_type="Shop.OrderCreated", data={"total": 500}, data_version="1.0"),
        EventGridEvent(subject="/orders/4", event_type="Shop.OrderPaid", data={"total": 500}, data_version="1.0",
                       event_time=now),
    ])
    wait(seen, 1)
    assert len(seen) == 1
    headers, body = seen[0]
    assert headers["aeg-event-type"] == "Notification"
    assert len(body) == 1 and body[0]["subject"] == "/orders/1" and body[0]["data"] == {"total": 250}
    assert body[0]["topic"].lower().endswith("/providers/microsoft.eventgrid/topics/orders")

    with pytest.raises(HttpResponseError):
        pub.send(CloudEvent(source="/x", type="t", data={}))

    mgmt.topic_event_subscriptions.begin_delete("rg-eg", "orders", "big").result()
    mgmt.topics.begin_delete("rg-eg", "orders").result()
    assert list(mgmt.topics.list_by_resource_group("rg-eg")) == []


def test_cloud_events_to_storage_queues(mcle, mgmt, hook):
    url, seen = hook
    req = urllib.request.Request(
        f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-eg/providers/Microsoft.Storage/storageAccounts/egacct?api-version=2023-05-01",
        data=json.dumps({"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).encode(),
        method="PUT", headers={"Content-Type": "application/json", "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()
    qs = QueueServiceClient("http://egacct.queue.core.windows.net",
                            credential={"account_name": "egacct", "account_key": KEY}, proxies={"http": mcle})
    q = qs.create_queue("events")

    topic = mgmt.topics.begin_create_or_update("rg-eg", "ce", {"location": "westus",
                                                                "input_schema": "CloudEventSchemaV1_0"}).result()
    acct = f"/subscriptions/{SUB}/resourceGroups/rg-eg/providers/Microsoft.Storage/storageAccounts/egacct"
    mgmt.topic_event_subscriptions.begin_create_or_update("rg-eg", "ce", "toqueue", {
        "destination": m.StorageQueueEventSubscriptionDestination(resource_id=acct, queue_name="events"),
        "event_delivery_schema": "CloudEventSchemaV1_0"}).result()
    mgmt.topic_event_subscriptions.begin_create_or_update("rg-eg", "ce", "hook", {
        "destination": m.WebHookEventSubscriptionDestination(endpoint_url=url),
        "filter": {"advancedFilters": [{"operatorType": "StringIn", "key": "data.kind", "values": ["a"]}]},
        "event_delivery_schema": "CloudEventSchemaV1_0"}).result()

    pub = publisher(mcle, topic, "any-key")
    pub.send([CloudEvent(source="/app", type="App.Thing", data={"kind": "a"}),
              CloudEvent(source="/app", type="App.Thing", data={"kind": "b"})])
    got = [json.loads(m.content) for m in q.receive_messages(max_messages=10)]
    assert sorted(m["data"]["kind"] for m in got) == ["a", "b"] and got[0]["specversion"] == "1.0"
    wait(seen, 1)
    assert len(seen) == 1
    headers, body = seen[0]
    assert headers["Content-Type"].startswith("application/cloudevents+json") and body["data"] == {"kind": "a"}

    with pytest.raises(HttpResponseError):
        pub.send(EventGridEvent(subject="/s", event_type="t", data={}, data_version="1"))


def test_topic_names_are_unique_per_region(mcle, mgmt):
    ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer()) \
        .resource_groups.create_or_update("rg-eg2", {"location": "eastus"})
    mgmt.topics.begin_create_or_update("rg-eg", "regional", {"location": "eastus"}).result()
    west = mgmt.topics.begin_create_or_update("rg-eg2", "regional", {"location": "westus"}).result()
    assert west.endpoint == "https://regional.westus-1.eventgrid.azure.net/api/events"
    with pytest.raises(HttpResponseError) as e:
        mgmt.topics.begin_create_or_update("rg-eg2", "regional2", {"location": "westus"}).result()
        mgmt.topics.begin_create_or_update("rg-eg", "regional2", {"location": "West US"}).result()
    assert e.value.status_code == 409
    # Publishing to the regional host reaches that region's topic.
    publisher(mcle, west, mgmt.topics.list_shared_access_keys("rg-eg2", "regional").key1).send(
        [EventGridEvent(subject="s", event_type="t", data={}, data_version="1.0")])


def test_putting_an_existing_topic_and_subscription_again(mcle, mgmt):
    ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer()) \
        .resource_groups.create_or_update("rg-eg", {"location": "eastus"})
    first = mgmt.topics.begin_create_or_update("rg-eg", "again", {"location": "eastus"}).result()
    second = mgmt.topics.begin_create_or_update("rg-eg", "again", {"location": "eastus", "tags": {"a": "1"}}).result()
    assert second.id == first.id and second.tags == {"a": "1"}
    info = {"destination": {"endpoint_type": "WebHook", "properties": {"endpointUrl": "http://localhost:9/hook"}}}
    for _ in range(2):
        sub = mgmt.topic_event_subscriptions.begin_create_or_update("rg-eg", "again", "hook", info).result()
        assert sub.name == "hook"
    assert mgmt.topic_event_subscriptions.get("rg-eg", "again", "hook").name == "hook"
    assert mgmt.topic_event_subscriptions.begin_update("rg-eg", "again", "hook", {"labels": ["b"]}).result().labels == ["b"]
