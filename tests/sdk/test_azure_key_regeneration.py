# verifies(L2): azure/servicebus: Namespaces_RegenerateKeys, Queues_RegenerateKeys, Topics_RegenerateKeys
# verifies(L2): azure/eventhub: Namespaces_RegenerateKeys, EventHubs_RegenerateKeys
# verifies(L2): azure/redis: Redis_RegenerateKey
import base64
import uuid

import pytest
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.eventhub import EventHubManagementClient
from azure.mgmt.redis import RedisManagementClient
from azure.mgmt.servicebus import ServiceBusManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
ROOT = "RootManageSharedAccessKey"
GIVEN = base64.b64encode(b"k" * 32).decode()


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def client(kind, mcle):
    return kind(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())


def check(ops, *rule):
    """Regenerate each key of a rule and read the result back."""
    before = ops.list_keys(*rule)
    primary = ops.regenerate_keys(*rule, {"keyType": "PrimaryKey"})
    assert primary.primary_key != before.primary_key and primary.secondary_key == before.secondary_key
    assert primary.primary_key in primary.primary_connection_string
    given = ops.regenerate_keys(*rule, {"keyType": "SecondaryKey", "key": GIVEN})
    assert given.secondary_key == GIVEN and given.primary_key == primary.primary_key
    assert ops.list_keys(*rule).secondary_connection_string.count(GIVEN) == 1


def test_service_bus_keys(mcle):
    bus = client(ServiceBusManagementClient, mcle)
    rg, ns = f"rg{uuid.uuid4().hex[:8]}", f"sbns{uuid.uuid4().hex[:10]}"
    bus.namespaces.begin_create_or_update(rg, ns, {"location": "eastus"}).result()
    check(bus.namespaces, rg, ns, ROOT)
    bus.queues.create_or_update(rg, ns, "q", {})
    bus.queues.create_or_update_authorization_rule(rg, ns, "q", "r", {"properties": {"rights": ["Listen"]}})
    check(bus.queues, rg, ns, "q", "r")
    bus.topics.create_or_update(rg, ns, "t", {})
    bus.topics.create_or_update_authorization_rule(rg, ns, "t", "r", {"properties": {"rights": ["Send"]}})
    check(bus.topics, rg, ns, "t", "r")


def test_event_hub_keys(mcle):
    hubs = client(EventHubManagementClient, mcle)
    rg, ns = f"rg{uuid.uuid4().hex[:8]}", f"ehns{uuid.uuid4().hex[:10]}"
    hubs.namespaces.begin_create_or_update(rg, ns, {"location": "eastus"}).result()
    check(hubs.namespaces, rg, ns, ROOT)
    hubs.event_hubs.create_or_update(rg, ns, "h", {})
    hubs.event_hubs.create_or_update_authorization_rule(rg, ns, "h", "r", {"properties": {"rights": ["Listen"]}})
    check(hubs.event_hubs, rg, ns, "h", "r")


def test_redis_keys(mcle):
    redis = client(RedisManagementClient, mcle).redis
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"cache{uuid.uuid4().hex[:10]}"
    redis.begin_create(rg, name, {"location": "eastus", "sku": {"name": "Basic", "family": "C", "capacity": 0}}).result()
    before = redis.list_keys(rg, name)
    after = redis.regenerate_key(rg, name, {"keyType": "Secondary"})
    assert after.secondary_key != before.secondary_key and after.primary_key == before.primary_key
    assert redis.list_keys(rg, name).secondary_key == after.secondary_key
    with pytest.raises(HttpResponseError):
        redis.regenerate_key(rg, name, {"keyType": "Tertiary"})
