# verifies(L2): ibm/resourcecontroller: create_resource_instance, get_resource_instance, list_resource_instances, update_resource_instance, delete_resource_instance
# verifies(L2): ibm/resourcecontroller: lock_resource_instance, unlock_resource_instance, cancel_lastop_resource_instance
# verifies(L2): ibm/resourcecontroller: create_resource_key, get_resource_key, list_resource_keys, list_resource_keys_for_instance, update_resource_key, delete_resource_key
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2


@pytest.fixture
def rc(mcle):
    client = ResourceControllerV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    client.set_service_url(mcle)
    return client


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


def test_resource_instances(rc):
    inst = rc.create_resource_instance(name="store", target="bluemix-global", resource_group="rg-ctl",
                                       resource_plan_id="cloud-object-storage-standard", tags=["a"],
                                       parameters={"k": "v"}).get_result()
    guid = inst["guid"]
    assert inst["name"] == "store" and inst["state"] == "active" and inst["crn"].startswith("crn:v1:bluemix:public:")
    assert inst["resource_group_id"] == "rg-ctl" and inst["resource_plan_id"] == "cloud-object-storage-standard"

    got = rc.get_resource_instance(guid).get_result()
    assert got["id"] == inst["id"] and got["parameters"] == {"k": "v"}
    assert rc.get_resource_instance(inst["crn"]).get_result()["guid"] == guid

    listed = rc.list_resource_instances(name="store").get_result()
    assert [r["guid"] for r in listed["resources"]] == [guid] and listed["rows_count"] == 1
    assert rc.list_resource_instances(name="other").get_result()["resources"] == []
    assert rc.list_resource_instances(resource_group_id="rg-none").get_result()["resources"] == []

    upd = rc.update_resource_instance(guid, name="store2", parameters={"k": "w"}).get_result()
    assert upd["name"] == "store2" and rc.get_resource_instance(guid).get_result()["parameters"] == {"k": "w"}

    assert rc.lock_resource_instance(guid).get_result()["locked"] is True
    assert status(rc.delete_resource_instance, guid) == 409
    assert rc.unlock_resource_instance(guid).get_result()["locked"] is False
    assert rc.cancel_lastop_resource_instance(guid).get_result()["guid"] == guid

    assert rc.delete_resource_instance(guid).get_status_code() == 202
    assert rc.get_resource_instance(guid).get_result()["state"] == "removed"
    assert rc.list_resource_instances(name="store2").get_result()["resources"] == []
    assert [r["guid"] for r in rc.list_resource_instances(name="store2", state="removed").get_result()["resources"]] == [guid]
    assert status(rc.delete_resource_instance, guid) == 404
    assert status(rc.get_resource_instance, "00000000-0000-0000-0000-000000000000") == 404
    assert status(rc.create_resource_instance, name="", target="x", resource_group="rg", resource_plan_id="p") == 400


def test_resource_keys(rc):
    inst = rc.create_resource_instance(name="bucket-host", target="bluemix-global", resource_group="rg1",
                                       resource_plan_id="cloud-object-storage-standard").get_result()
    key = rc.create_resource_key(name="cred", source=inst["guid"], role="Writer",
                                 parameters={"HMAC": True}).get_result()
    kid = key["guid"]
    assert key["name"] == "cred" and key["state"] == "active" and key["source_crn"] == inst["crn"]
    assert key["credentials"]["apikey"] and key["credentials"]["cos_hmac_keys"]["access_key_id"]

    assert rc.get_resource_key(kid).get_result()["credentials"]["apikey"] == key["credentials"]["apikey"]
    assert [k["guid"] for k in rc.list_resource_keys(name="cred").get_result()["resources"]] == [kid]
    assert [k["guid"] for k in rc.list_resource_keys_for_instance(inst["guid"]).get_result()["resources"]] == [kid]
    assert rc.update_resource_key(kid, name="cred2").get_result()["name"] == "cred2"
    assert rc.get_resource_key(kid).get_result()["name"] == "cred2"

    assert rc.delete_resource_key(kid).get_status_code() == 204
    assert rc.list_resource_keys_for_instance(inst["guid"]).get_result()["resources"] == []
    assert status(rc.get_resource_key, "00000000-0000-0000-0000-000000000000") == 404
    assert status(rc.create_resource_key, name="x", source="00000000-0000-0000-0000-000000000000") == 404

    rc.create_resource_key(name="again", source=inst["guid"])
    rc.delete_resource_instance(inst["guid"])
    assert rc.list_resource_keys_for_instance(inst["guid"]).get_result()["resources"] == []
