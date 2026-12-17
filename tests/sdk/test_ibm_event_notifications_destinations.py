# verifies(L2): ibm/eventnotifications: create_destination, list_destinations, get_destination, update_destination, delete_destination, test_destination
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


def hook(url):
    return {"params": {"url": url, "verb": "post"}}


def test_destination_crud(en):
    c, guid = en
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

    r = c.test_destination(guid, d["id"])
    assert r.get_status_code() == 202

    c.delete_destination(guid, d["id"])
    with pytest.raises(ApiException) as e:
        c.get_destination(guid, d["id"])
    assert e.value.status_code == 404
    with pytest.raises(ApiException) as e:
        c.test_destination(guid, d["id"])
    assert e.value.status_code == 404
    assert [x["name"] for x in c.list_destinations(guid).get_result()["destinations"]] == ["hook-b"]
