# verifies(L2): azure/queue: Queue_Create, Queue_Delete, Queue_GetProperties, Queue_SetMetadata, Service_ListQueuesSegment
# verifies(L1): azure/queue: Service_GetStatistics
# verifies(L2): azure/queue: Queue_GetAccessPolicy, Queue_SetAccessPolicy, Service_GetProperties, Service_SetProperties
# verifies(L2): azure/queue: Messages_Enqueue, Messages_Dequeue, Messages_Peek, Messages_Clear, MessageId_Update, MessageId_Delete
import base64
import json
import time
import urllib.request

import pytest
from azure.core.exceptions import HttpResponseError
from azure.storage.queue import CorsRule
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.storage.queue import QueueServiceClient

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-queue{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()


@pytest.fixture
def svc(mcle):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    _arm(mcle, "/providers/Microsoft.Storage/storageAccounts/queueacct1?api-version=2023-05-01",
         {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}})
    return QueueServiceClient("http://queueacct1.queue.core.windows.net",
                              credential={"account_name": "queueacct1", "account_key": KEY}, proxies={"http": mcle})


def test_queues_and_metadata(svc):
    q = svc.create_queue("jobs", metadata={"team": "a"})
    svc.create_queue("jobs-2")
    with pytest.raises(ResourceExistsError):
        svc.create_queue("jobs", metadata={"team": "b"})
    q.set_queue_metadata({"team": "c"})
    props = q.get_queue_properties()
    assert props.metadata == {"team": "c"} and props.approximate_message_count == 0
    listed = list(svc.list_queues(name_starts_with="jobs", include_metadata=True))
    assert [(x.name, x.metadata) for x in listed] == [("jobs", {"team": "c"}), ("jobs-2", {})]
    assert [x.name for x in svc.list_queues(results_per_page=1)][:2] == ["jobs", "jobs-2"]
    svc.delete_queue("jobs-2")
    with pytest.raises(ResourceNotFoundError):
        svc.get_queue_client("jobs-2").get_queue_properties()


def test_messages(svc):
    q = svc.create_queue("work")
    sent = q.send_message("hello <world> & co")
    q.send_message("second")
    q.send_message("later", visibility_timeout=60)
    assert q.get_queue_properties().approximate_message_count == 3
    peeked = q.peek_messages(max_messages=5)
    assert [m.content for m in peeked] == ["hello <world> & co", "second"] and peeked[0].dequeue_count == 0

    got = list(q.receive_messages(messages_per_page=2, visibility_timeout=1, max_messages=2))
    assert [m.content for m in got] == ["hello <world> & co", "second"]
    assert got[0].id == sent.id and got[0].dequeue_count == 1 and got[0].pop_receipt
    assert q.receive_message() is None

    q.delete_message(got[0])
    upd = q.update_message(got[1], content="changed", visibility_timeout=0)
    assert upd.pop_receipt
    m = q.receive_message(visibility_timeout=30)
    assert (m.content, m.dequeue_count) == ("changed", 2)
    with pytest.raises(HttpResponseError) as e:
        q.delete_message(m.id, "wrong")
    assert e.value.status_code == 400
    q.delete_message(m)
    with pytest.raises(ResourceNotFoundError):
        q.delete_message(m)

    fresh = q.send_message("gone")
    q.delete_message(fresh.id, fresh.pop_receipt)
    q.send_message("short", time_to_live=1)
    time.sleep(1.1)
    assert [m.content for m in q.peek_messages(max_messages=5)] == []
    q.clear_messages()
    assert q.get_queue_properties().approximate_message_count == 0


def test_access_policy_and_service_properties(svc):
    from azure.storage.queue import AccessPolicy, QueueSasPermissions, QueueAnalyticsLogging
    q = svc.create_queue("acl")
    q.set_queue_access_policy({"read-only": AccessPolicy(permission=QueueSasPermissions(read=True),
                                                         start="2026-01-01T00:00:00Z", expiry="2027-01-01T00:00:00Z")})
    ids = q.get_queue_access_policy()
    assert list(ids) == ["read-only"] and ids["read-only"].permission == "r"
    with pytest.raises((HttpResponseError, ValueError)):
        q.set_queue_access_policy({f"p{i}": AccessPolicy() for i in range(6)})
    q.set_queue_access_policy({})
    assert q.get_queue_access_policy() == {}

    svc.set_service_properties(analytics_logging=QueueAnalyticsLogging(read=True))
    assert svc.get_service_properties()["analytics_logging"].read is True
    svc.set_service_properties(cors=[CorsRule(["*"], ["GET"])])
    got = svc.get_service_properties()
    assert got["cors"][0].allowed_methods == "GET" and got["analytics_logging"].read is True
    assert svc.get_service_stats()["geo_replication"]["status"] == "live"
