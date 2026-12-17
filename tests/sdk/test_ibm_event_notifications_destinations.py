# verifies(L2): ibm/eventnotifications: create_destination, list_destinations, get_destination, update_destination, delete_destination, test_destination
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_eventnotifications.event_notifications_v1 import EventNotificationsV1
from ibm_platform_services import ResourceControllerV2


@pytest.fixture
def en(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    guid = rc.create_resource_instance(name="en", target="us-south", resource_group="rg1",
                                       resource_plan_id="event-notifications-standard").get_result()["guid"]
    client = EventNotificationsV1(authenticator=auth)
    client.set_service_url(f"{mcle}/event-notifications")
    client.set_default_headers({"Host": "us-south.event-notifications.cloud.ibm.com"})
    return client, guid


@pytest.fixture
def receiver():
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append((self.path, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_port}", seen
    srv.shutdown()


def hook(url):
    return {"params": {"url": url, "verb": "post"}}


def test_destination_crud(en, receiver):
    c, guid = en
    url, seen = receiver
    d = c.create_destination(guid, name="hook-a", type="webhook", description="first",
                             config=hook("https://example.com/a")).get_result()
    assert d["name"] == "hook-a" and d["type"] == "webhook" and d["description"] == "first" and d["id"]
    assert d["subscription_count"] == 0
    c.create_destination(guid, name="hook-b", type="webhook", config=hook("https://example.com/b"))

    listed = c.list_destinations(guid).get_result()
    assert listed["total_count"] == 2
    assert sorted(x["name"] for x in listed["destinations"]) == ["hook-a", "hook-b"]

    got = c.get_destination(guid, d["id"]).get_result()
    assert got["config"]["params"]["url"] == "https://example.com/a"

    upd = c.update_destination(guid, d["id"], name="hook-a2", description="second",
                               collect_failed_events=True, config=hook("https://example.com/a2")).get_result()
    assert upd["name"] == "hook-a2" and upd["description"] == "second"
    assert upd["config"]["params"]["url"] == "https://example.com/a2"
    assert c.get_destination(guid, d["id"]).get_result()["name"] == "hook-a2"

    with pytest.raises(ApiException) as e:
        c.create_destination(guid, name="hook-b", type="webhook", config=hook("https://example.com/x"))
    assert e.value.status_code == 409

    live = c.create_destination(guid, name="live", type="webhook", config=hook(f"{url}/test")).get_result()
    r = c.test_destination(guid, live["id"])
    assert r.get_status_code() == 202
    nid = r.get_result()["notification_id"]
    for _ in range(50):
        if seen:
            break
        time.sleep(0.1)
    assert [(p, b["id"], b["type"]) for p, b in seen] == [("/test", nid, "com.ibm.cloud.event-notifications.test")]
    assert c.test_destination(guid, d["id"]).get_status_code() == 202

    c.delete_destination(guid, d["id"])
    with pytest.raises(ApiException) as e:
        c.get_destination(guid, d["id"])
    assert e.value.status_code == 404
    with pytest.raises(ApiException) as e:
        c.test_destination(guid, d["id"])
    assert e.value.status_code == 404
    assert [x["name"] for x in c.list_destinations(guid).get_result()["destinations"]] == ["hook-b", "live"]
