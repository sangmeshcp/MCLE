# verifies(L2): ibm/eventnotifications: send_notifications, create_sources, list_sources, get_source, update_source, delete_source
# verifies(L2): ibm/eventnotifications: create_topic, list_topics, get_topic, replace_topic, delete_topic
# verifies(L2): ibm/eventnotifications: create_subscription, list_subscriptions, get_subscription, update_subscription, delete_subscription
import json
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_eventnotifications.event_notifications_v1 import EventNotificationsV1, NotificationCreate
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
def hook():
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append((self.path, self.headers, json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    srv = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{srv.server_port}", seen
    srv.shutdown()


def note(source, kind, **data):
    return NotificationCreate(id="n-" + kind, source="app/billing", ibmensourceid=source, type=kind, specversion="1.0", time="2026-01-01T00:00:00Z",
                              ibmenseverity="HIGH", ibmendefaultshort="short", ibmendefaultlong="long", data=data)


def test_notifications_route_through_topic_rules(en, hook):
    c, guid = en
    url, seen = hook
    src = c.create_sources(guid, name="app", description="d", enabled=True).get_result()
    assert src["id"].endswith(":api") and src["enabled"] is True
    dest = c.create_destination(guid, name="hook", type="webhook", config={"params": {
        "url": f"{url}/in", "verb": "post", "custom_headers": {"X-Token": "t"}}}).get_result()
    topic = c.create_topic(guid, name="certs", sources=[{"id": src["id"], "rules": [{
        "enabled": True, "event_type_filter": "$.notification_event_info.event_type == 'cert'",
        "notification_filter": "$.notification.days < 30 || $.notification.urgent == true"}]}]).get_result()
    sub = c.create_subscription(guid, name="ops", destination_id=dest["id"], topic_id=topic["id"]).get_result()
    assert sub["destination_type"] == "webhook" and sub["topic_name"] == "certs"

    got = c.get_topic(guid, topic["id"]).get_result()
    assert got["subscription_count"] == 1 and got["sources"][0]["name"] == "app"
    listed = got["subscriptions"][0]
    assert listed["topic_id"] == topic["id"] and listed["destination_type"] == dest["type"]
    assert listed["description"] == "" and listed["updated_at"]

    r = c.send_notifications(guid, body=note(src["id"], "cert", urgent=True))
    assert r.get_status_code() == 202 and r.get_result()["id"] == "n-cert"
    c.send_notifications(guid, body=note(src["id"], "other", urgent=True))
    c.send_notifications(guid, body=note(src["id"], "cert", urgent=False, days=90))
    c.send_notifications(guid, body=note(src["id"], "cert", urgent=False, days=10))
    end = time.time() + 5
    while not seen and time.time() < end:
        time.sleep(0.05)
    time.sleep(0.2)
    assert len(seen) == 2
    path, headers, body = next(s for s in seen if "urgent" in s[2]["data"] and s[2]["data"]["urgent"])
    assert path == "/in" and headers["X-Token"] == "t" and body["type"] == "cert" and body["data"] == {"urgent": True}

    with pytest.raises(ApiException) as e:
        c.delete_topic(guid, topic["id"])
    assert e.value.status_code == 409
    c.update_subscription(guid, sub["id"], description="new")
    assert c.get_subscription(guid, sub["id"]).get_result()["description"] == "new"
    assert c.list_subscriptions(guid).get_result()["total_count"] == 1
    c.delete_subscription(guid, sub["id"])
    c.replace_topic(guid, topic["id"], name="certs2", sources=[])
    assert [t["name"] for t in c.list_topics(guid).get_result()["topics"]] == ["certs2"]
    c.delete_topic(guid, topic["id"])

    c.update_source(guid, src["id"], enabled=False)
    with pytest.raises(ApiException) as e:
        c.send_notifications(guid, body=note(src["id"], "cert"))
    assert e.value.status_code == 400
    assert c.list_sources(guid).get_result()["sources"][0]["enabled"] is False
    c.delete_source(guid, src["id"])
    with pytest.raises(ApiException) as e:
        c.get_source(guid, src["id"])
    assert e.value.status_code == 404
