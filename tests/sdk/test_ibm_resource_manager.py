# verifies(L2): ibm/resourcemanager: create_resource_group, get_resource_group, list_resource_groups, update_resource_group, delete_resource_group
# verifies(L2): ibm/resourcemanager: list_quota_definitions, get_quota_definition
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceManagerV2


@pytest.fixture
def rm(mcle):
    client = ResourceManagerV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    client.set_service_url(mcle)
    client.set_default_headers({"Host": "resource-controller.cloud.ibm.com"})
    return client


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


def test_resource_groups(rm):
    created = rm.create_resource_group(name="team-a").get_result()
    gid = created["id"]
    assert created["crn"].endswith(f"resource-group:{gid}")

    g = rm.get_resource_group(gid).get_result()
    assert g["name"] == "team-a" and g["state"] == "ACTIVE" and g["default"] is False and g["crn"] == created["crn"]
    assert g["quota_id"]
    assert [x["id"] for x in rm.list_resource_groups(name="team-a").get_result()["resources"]] == [gid]
    assert rm.list_resource_groups(name="nope").get_result()["resources"] == []

    defaults = rm.list_resource_groups(default=True).get_result()["resources"]
    assert len(defaults) == 1 and defaults[0]["name"] == "Default" and gid not in [d["id"] for d in defaults]
    assert gid in [x["id"] for x in rm.list_resource_groups().get_result()["resources"]]

    upd = rm.update_resource_group(gid, name="team-b").get_result()
    assert upd["name"] == "team-b" and upd["id"] == gid
    assert rm.get_resource_group(gid).get_result()["name"] == "team-b"
    assert rm.update_resource_group(gid, state="SUSPENDED").get_result()["state"] == "SUSPENDED"
    assert rm.get_resource_group(gid).get_result()["name"] == "team-b"

    assert status(rm.create_resource_group, name="team-b") == 409
    rm.delete_resource_group(gid)
    assert status(rm.get_resource_group, gid) == 404
    assert status(rm.delete_resource_group, gid) == 404
    assert status(rm.update_resource_group, defaults[0]["id"], name="renamed") == 400
    assert status(rm.delete_resource_group, defaults[0]["id"]) == 400


def test_quota_definitions(rm):
    quotas = rm.list_quota_definitions().get_result()["resources"]
    assert quotas and all(q["id"] and q["name"] for q in quotas)
    q = rm.get_quota_definition(quotas[0]["id"]).get_result()
    assert q["id"] == quotas[0]["id"] and q["name"] == quotas[0]["name"]
    assert status(rm.get_quota_definition, "no-such-quota") == 404
