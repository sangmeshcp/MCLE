# verifies(L2): ibm/globalcatalog: list_catalog_entries, get_catalog_entry, get_child_objects
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import GlobalCatalogV1


@pytest.fixture
def gc(mcle):
    client = GlobalCatalogV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    client.set_service_url(mcle + "/api/v1")
    client.set_default_headers({"Host": "globalcatalog.cloud.ibm.com"})
    return client


def test_catalog_entries(gc):
    entries = gc.list_catalog_entries().get_result()["resources"]
    assert entries and all(e["kind"] == "service" and e["id"] and e["name"] for e in entries)
    assert gc.list_catalog_entries().get_result()["count"] == len(entries)

    first = entries[0]
    got = gc.get_catalog_entry(first["id"]).get_result()
    assert got["id"] == first["id"] and got["name"] == first["name"] and got["kind"] == "service"
    by_name = gc.list_catalog_entries(q=f"name:{first['name']}").get_result()["resources"]
    assert [e["id"] for e in by_name] == [first["id"]]
    assert gc.list_catalog_entries(q="name:no-such-service").get_result()["resources"] == []

    plans = gc.get_child_objects(first["id"], "plan").get_result()["resources"]
    assert plans and all(p["kind"] == "plan" for p in plans)
    plan = gc.get_catalog_entry(plans[0]["id"]).get_result()
    assert plan["id"] == plans[0]["id"] and plan["kind"] == "plan"
    assert isinstance(gc.get_child_objects(plans[0]["id"], "deployment").get_result()["resources"], list)

    with pytest.raises(ApiException) as e:
        gc.get_catalog_entry("no-such-entry")
    assert e.value.status_code == 404
    with pytest.raises(ApiException) as e:
        gc.get_child_objects("no-such-entry", "plan")
    assert e.value.status_code == 404
