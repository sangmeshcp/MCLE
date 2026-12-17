# verifies(L2): ibm/secretsmanager: create_secret_group, list_secret_groups, get_secret_group, update_secret_group, delete_secret_group
# verifies(L2): ibm/secretsmanager: list_secrets, update_secret_metadata
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from ibm_secrets_manager_sdk.secrets_manager_v2 import SecretsManagerV2


@pytest.fixture
def sm(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    guid = rc.create_resource_instance(name="sm", target="us-south", resource_group="rg1",
                                       resource_plan_id="secrets-manager-trial").get_result()["guid"]
    client = SecretsManagerV2(authenticator=auth)
    client.set_service_url(mcle)
    client.set_default_headers({"Host": f"{guid}.us-south.secrets-manager.appdomain.cloud"})
    return client


def test_secret_groups(sm):
    g = sm.create_secret_group(name="team-a", description="first").get_result()
    assert g["name"] == "team-a" and g["description"] == "first" and g["id"]
    names = [x["name"] for x in sm.list_secret_groups().get_result()["secret_groups"]]
    assert "team-a" in names and "default" in names
    assert sm.get_secret_group(id=g["id"]).get_result()["name"] == "team-a"
    upd = sm.update_secret_group(id=g["id"], secret_group_patch={"name": "team-b", "description": "second"}).get_result()
    assert upd["name"] == "team-b" and upd["description"] == "second"

    sm.create_secret(secret_prototype={"secret_type": "arbitrary", "name": "s1", "payload": "x", "secret_group_id": g["id"]})
    sm.create_secret(secret_prototype={"secret_type": "arbitrary", "name": "s2", "payload": "y"})
    in_group = sm.list_secrets(groups=[g["id"]]).get_result()
    assert [s["name"] for s in in_group["secrets"]] == ["s1"] and in_group["total_count"] == 1
    assert {s["name"] for s in sm.list_secrets().get_result()["secrets"]} == {"s1", "s2"}

    sid = in_group["secrets"][0]["id"]
    meta = sm.update_secret_metadata(id=sid, secret_metadata_patch={"description": "patched", "labels": ["a"]}).get_result()
    assert meta["description"] == "patched" and meta["labels"] == ["a"]

    with pytest.raises(ApiException) as e:
        sm.delete_secret_group(id=g["id"])
    assert e.value.status_code == 409
    sm.delete_secret(id=sid)
    sm.delete_secret_group(id=g["id"])
    with pytest.raises(ApiException) as e:
        sm.get_secret_group(id=g["id"])
    assert e.value.status_code == 404
