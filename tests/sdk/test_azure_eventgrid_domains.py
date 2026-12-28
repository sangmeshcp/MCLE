# verifies(L2): azure/eventgrid: Domains_CreateOrUpdate, Domains_Get, Domains_Update, Domains_Delete, Domains_ListByResourceGroup, Domains_ListBySubscription, DomainTopics_CreateOrUpdate, DomainTopics_Get, DomainTopics_Delete, DomainTopics_ListByDomain, DomainEventSubscriptions_CreateOrUpdate, DomainEventSubscriptions_Get, DomainEventSubscriptions_Update, DomainEventSubscriptions_Delete, DomainEventSubscriptions_List, DomainTopicEventSubscriptions_CreateOrUpdate, DomainTopicEventSubscriptions_Get, DomainTopicEventSubscriptions_Update, DomainTopicEventSubscriptions_Delete, DomainTopicEventSubscriptions_List, EventSubscriptions_CreateOrUpdate, EventSubscriptions_Get, EventSubscriptions_Update, EventSubscriptions_Delete, Domains_ListSharedAccessKeys, Domains_RegenerateKey, DomainEventSubscriptions_GetFullUrl, DomainEventSubscriptions_GetDeliveryAttributes, DomainTopicEventSubscriptions_GetFullUrl, DomainTopicEventSubscriptions_GetDeliveryAttributes, EventSubscriptions_GetFullUrl, EventSubscriptions_GetDeliveryAttributes
"""Event Grid domains and event subscriptions named by scope, with delivery to storage queues."""
import base64
import json
import time
import uuid

import pytest
from azure.core.credentials import AzureKeyCredential
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.eventgrid import EventGridEvent, EventGridPublisherClient
from azure.mgmt.eventgrid import EventGridManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.storage.queue import QueueServiceClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def client(kind, mcle):
    return kind(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())


@pytest.fixture
def setup(mcle):
    grid = client(EventGridManagementClient, mcle)
    storage = client(StorageManagementClient, mcle)
    rg, account = f"rg{uuid.uuid4().hex[:8]}", f"st{uuid.uuid4().hex[:12]}"
    made = storage.storage_accounts.begin_create(
        rg, account, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    key = storage.storage_accounts.list_keys(rg, account).as_dict()["keys"][0]["value"]
    queues = QueueServiceClient(f"http://{account}.queue.core.windows.net",
                                credential={"account_name": account, "account_key": key},
                                proxies={"http": mcle})

    def queue(name):
        queues.create_queue(name)
        return {"properties": {"destination": {"endpointType": "StorageQueue", "properties": {
            "resourceId": made.id, "queueName": name}}}}

    def received(name):
        deadline, got = time.time() + 3, []
        while time.time() < deadline and not got:
            for m in queues.get_queue_client(name).receive_messages():
                got.append(json.loads(base64.b64decode(m.content) if not m.content.startswith("{") else m.content))
            time.sleep(0.05)
        return got

    return grid, rg, queue, received


def test_domain_publishing_reaches_domain_and_topic_subscriptions(setup, mcle):
    grid, rg, queue, received = setup
    name = f"dom{uuid.uuid4().hex[:10]}"
    domain = grid.domains.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    assert domain.endpoint == f"https://{name}.eastus-1.eventgrid.azure.net/api/events"
    grid.domains.begin_update(rg, name, {"tags": {"a": "b"}}).result()
    assert [d.name for d in grid.domains.list_by_resource_group(rg)] == [name]
    assert name in [d.name for d in grid.domains.list_by_subscription()]
    keys = grid.domains.list_shared_access_keys(rg, name)
    grid.domains.regenerate_key(rg, name, {"keyName": "key1"})

    # Subscribing to a topic the domain does not have yet creates it.
    subs = grid.domain_topic_event_subscriptions
    subs.begin_create_or_update(rg, name, "orders", "orders", queue("orders")).result()
    assert [t.name for t in grid.domain_topics.list_by_domain(rg, name)] == ["orders"]
    assert subs.get(rg, name, "orders", "orders").name == "orders"
    assert [s.name for s in subs.list(rg, name, "orders")] == ["orders"]
    subs.begin_update(rg, name, "orders", "orders", {"labels": ["x"]}).result()
    subs.get_delivery_attributes(rg, name, "orders", "orders")
    grid.domain_topics.begin_create_or_update(rg, name, "bills").result()
    assert grid.domain_topics.get(rg, name, "bills").name == "bills"
    everything = grid.domain_event_subscriptions
    everything.begin_create_or_update(rg, name, "all", queue("all")).result()
    assert everything.get(rg, name, "all").name == "all"
    assert [s.name for s in everything.list(rg, name)] == ["all"]
    everything.begin_update(rg, name, "all", {"labels": ["x"]}).result()
    everything.get_delivery_attributes(rg, name, "all")

    publisher = EventGridPublisherClient(domain.endpoint.replace("https", "http"), AzureKeyCredential(keys.key1))
    def publish(events):
        # The basic-tier client drops constructor transport options; per-call ones still apply.
        publisher.send(events, proxies={"http": mcle})

    publish([EventGridEvent(subject="s", event_type="t", data={}, data_version="1", topic="orders")])
    (got,) = received("orders")
    assert got["topic"].endswith(f"/domains/{name}/topics/orders")
    assert received("all")
    publish([EventGridEvent(subject="s", event_type="t", data={}, data_version="1", topic="bills")])
    assert received("all") and not received("orders")
    with pytest.raises(HttpResponseError):
        publish([EventGridEvent(subject="s", event_type="t", data={}, data_version="1")])

    subs.begin_delete(rg, name, "orders", "orders").result()
    everything.begin_delete(rg, name, "all").result()
    grid.domain_topics.begin_delete(rg, name, "orders").result()
    grid.domains.begin_delete(rg, name).result()
    with pytest.raises(ResourceNotFoundError):
        grid.domains.get(rg, name)


def test_event_subscriptions_by_scope(setup, mcle):
    grid, rg, queue, _ = setup
    name = f"top{uuid.uuid4().hex[:10]}"
    topic = grid.topics.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    subs = grid.event_subscriptions
    subs.begin_create_or_update(topic.id, "s1", queue("scoped")).result()
    got = subs.get(topic.id, "s1")
    assert got.topic.lower() == topic.id.lower()
    # The same subscription the topic lists.
    assert [s.name for s in grid.topic_event_subscriptions.list(rg, name)] == ["s1"]
    subs.begin_update(topic.id, "s1", {"labels": ["x"]}).result()
    assert subs.get(topic.id, "s1").labels == ["x"]
    subs.get_delivery_attributes(topic.id, "s1")
    hook = {"properties": {"destination": {"endpointType": "WebHook",
                                           "properties": {"endpointUrl": "https://example.invalid/h?c=1"}}}}
    subs.begin_create_or_update(topic.id, "s2", hook).result()
    assert subs.get_full_url(topic.id, "s2").endpoint_url.endswith("?c=1")
    subs.begin_delete(topic.id, "s1").result()
    with pytest.raises(ResourceNotFoundError):
        subs.get(topic.id, "s1")
    with pytest.raises(HttpResponseError) as e:
        subs.begin_create_or_update(f"/subscriptions/{SUB}/resourceGroups/{rg}", "no", queue("never")).result()
    assert e.value.status_code == 501
