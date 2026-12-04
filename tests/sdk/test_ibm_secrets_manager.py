# verifies(L2): ibm/secretsmanager: create_secret, get_secret, get_secret_metadata, create_secret_version, list_secret_versions, get_secret_version, get_secret_version_metadata, update_secret_version_metadata, get_secret_by_name_type, delete_secret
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


def test_versions_rotate_current_and_previous(sm):
    s = sm.create_secret(secret_prototype={"secret_type": "arbitrary", "name": "api-key", "payload": "one",
                                           "version_custom_metadata": {"n": 1}}).get_result()
    sid = s["id"]
    assert s["payload"] == "one" and s["versions_total"] == 1

    v2 = sm.create_secret_version(secret_id=sid, secret_version_prototype={"payload": "two"}).get_result()
    assert v2["alias"] == "current" and v2["payload"] == "two"
    sm.create_secret_version(secret_id=sid, secret_version_prototype={"payload": "three"})

    assert sm.get_secret(id=sid).get_result()["payload"] == "three"
    meta = sm.get_secret_metadata(id=sid).get_result()
    assert meta["versions_total"] == 3 and "payload" not in meta
    prev = sm.get_secret_version(secret_id=sid, id="previous").get_result()
    assert (prev["payload"], prev["alias"], prev["id"]) == ("two", "previous", v2["id"])

    versions = sm.list_secret_versions(secret_id=sid).get_result()
    assert versions["total_count"] == 3
    assert [v.get("alias") for v in versions["versions"]] == ["current", "previous", None]
    assert all("payload" not in v for v in versions["versions"])
    first = versions["versions"][2]
    assert first["version_custom_metadata"] == {"n": 1}
    assert sm.get_secret_version(secret_id=sid, id=first["id"]).get_result()["payload"] == "one"

    upd = sm.update_secret_version_metadata(secret_id=sid, id=first["id"],
                                            secret_version_metadata_patch={"version_custom_metadata": {"n": 9}})
    assert upd.get_result()["version_custom_metadata"] == {"n": 9}
    got = sm.get_secret_version_metadata(secret_id=sid, id=first["id"]).get_result()
    assert got["version_custom_metadata"] == {"n": 9} and got["downloaded"] is True

    by_name = sm.get_secret_by_name_type(secret_type="arbitrary", name="api-key", secret_group_name="default")
    assert by_name.get_result()["payload"] == "three"

    sm.delete_secret(id=sid)
    with pytest.raises(ApiException) as e:
        sm.get_secret_version(secret_id=sid, id="current")
    assert e.value.status_code == 404
