# verifies(L2): ibm/kms: create_key, list_keys, get_key, get_key_metadata, patch_key, delete_key, key_action
# verifies(L2): ibm/kms: create_key_ring, list_key_rings, delete_key_ring, list_key_registrations
import base64
import json
import os

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from keyprotect import IbmKeyProtectApiV2


@pytest.fixture
def kp(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    guid = rc.create_resource_instance(name="kp", target="us-south", resource_group="rg1",
                                       resource_plan_id="kms-tiered-pricing").get_result()["guid"]
    client = IbmKeyProtectApiV2(authenticator=auth)
    client.set_service_url(mcle)
    client.set_default_headers({"Host": "us-south.kms.cloud.ibm.com"})
    return client, guid


def body(d):
    return json.dumps(d).encode()


def create(client, guid, **key):
    key.setdefault("type", "application/vnd.ibm.kms.key+json")
    req = {"metadata": {"collectionType": "application/vnd.ibm.kms.key+json", "collectionTotal": 1},
           "resources": [key]}
    return client.create_key(guid, body(req)).get_result()["resources"][0]


def b64(b):
    return base64.b64encode(b).decode()


def test_root_keys_wrap_and_rotate(kp):
    client, guid = kp
    key = create(client, guid, name="root", extractable=False)
    kid = key["id"]
    assert key["keyVersion"]["id"] == kid

    dek = os.urandom(32)
    w = client.wrap_key(kid, guid, key_action_wrap_body=body({"plaintext": b64(dek), "aad": ["tenant-a"]})).get_result()
    assert "plaintext" not in w and w["keyVersion"]["id"] == kid
    u = client.unwrap_key(kid, guid, body({"ciphertext": w["ciphertext"], "aad": ["tenant-a"]})).get_result()
    assert base64.b64decode(u["plaintext"]) == dek
    with pytest.raises(ApiException) as e:
        client.unwrap_key(kid, guid, body({"ciphertext": w["ciphertext"], "aad": ["tenant-b"]}))
    assert e.value.status_code == 400

    generated = client.wrap_key(kid, guid, key_action_wrap_body=body({})).get_result()
    assert len(base64.b64decode(generated["plaintext"])) == 32

    client.rotate_key(kid, guid, key_action_rotate_body=body({}))
    meta = client.get_key_metadata(kid, guid).get_result()["resources"][0]
    v2 = meta["keyVersion"]["id"]
    assert v2 != kid and meta["lastRotateDate"]
    old = client.unwrap_key(kid, guid, body({"ciphertext": w["ciphertext"], "aad": ["tenant-a"]})).get_result()
    assert old["keyVersion"]["id"] == kid
    r = client.rewrap_key(kid, guid, body({"ciphertext": w["ciphertext"], "aad": ["tenant-a"]})).get_result()
    assert r["keyVersion"]["id"] == v2
    u = client.unwrap_key(kid, guid, body({"ciphertext": r["ciphertext"], "aad": ["tenant-a"]})).get_result()
    assert base64.b64decode(u["plaintext"]) == dek and u["keyVersion"]["id"] == v2

    client.disable_key(kid, guid)
    with pytest.raises(ApiException) as e:
        client.wrap_key(kid, guid, key_action_wrap_body=body({"plaintext": b64(dek)}))
    assert e.value.status_code == 409
    client.enable_key(kid, guid)
    client.delete_key(kid, guid)
    with pytest.raises(ApiException) as e:
        client.unwrap_key(kid, guid, body({"ciphertext": r["ciphertext"], "aad": ["tenant-a"]}))
    assert e.value.status_code == 409


def test_imported_and_standard_keys(kp):
    client, guid = kp
    material = os.urandom(32)
    key = create(client, guid, name="byok", extractable=False, payload=b64(material))
    assert key["imported"] is True
    kid = key["id"]
    w = client.wrap_key(kid, guid, key_action_wrap_body=body({"plaintext": b64(b"d" * 32)})).get_result()
    with pytest.raises(ApiException) as e:
        client.rotate_key(kid, guid, key_action_rotate_body=body({}))
    assert e.value.status_code == 400
    client.rotate_key(kid, guid, key_action_rotate_body=body({"payload": b64(os.urandom(32))}))
    u = client.unwrap_key(kid, guid, body({"ciphertext": w["ciphertext"]})).get_result()
    assert base64.b64decode(u["plaintext"]) == b"d" * 32
    with pytest.raises(ApiException):
        create(client, guid, name="short", extractable=False, payload=b64(os.urandom(16)))

    std = create(client, guid, name="std", extractable=True, payload=b64(b"standard secret"))
    got = client.get_key(std["id"], guid).get_result()["resources"][0]
    assert base64.b64decode(got["payload"]) == b"standard secret"
    with pytest.raises(ApiException) as e:
        client.wrap_key(std["id"], guid, key_action_wrap_body=body({}))
    assert e.value.status_code == 400
    assert {k["name"] for k in client.get_keys(guid).get_result()["resources"]} >= {"byok", "std"}


def test_key_rings(kp):
    client, guid = kp
    client.create_key_ring("ring-a", guid)
    assert "ring-a" in [r["id"] for r in client.list_key_rings(guid).get_result()["resources"]]
    key = create(client, guid, name="in-ring", extractable=False)
    client.patch_key(key["id"], guid, key_patch_body=body({"keyRingID": "ring-a"}))
    assert client.get_key_metadata(key["id"], guid).get_result()["resources"][0]["keyRingID"] == "ring-a"
    assert client.get_registrations(key["id"], guid).get_result()["resources"] == []
    with pytest.raises(ApiException) as e:
        client.delete_key_ring("ring-a", guid)
    assert e.value.status_code == 409
    client.delete_key(key["id"], guid)
    client.delete_key_ring("ring-a", guid, force=True)


# verifies(L2): ibm/kms: create_key_alias, delete_key_alias, put_policy, get_policy, put_instance_policy, get_instance_policy
def test_aliases_and_policies(kp):
    client, guid = kp
    kid = create(client, guid, name="aliased", extractable=False)["id"]
    made = client.create_key_alias(kid, "my-alias", guid).get_result()["resources"][0]
    assert made["keyId"] == kid and made["alias"] == "my-alias"
    assert client.get_key("my-alias", guid).get_result()["resources"][0]["id"] == kid
    with pytest.raises(ApiException) as e:
        client.create_key_alias(kid, "my-alias", guid)
    assert e.value.status_code == 409
    client.delete_key_alias(kid, "my-alias", guid)
    assert client.get_key(kid, guid).get_result()["resources"][0]["aliases"] == []

    def policies(*resources):
        return {"metadata": {"collectionType": "application/vnd.ibm.kms.policy+json",
                             "collectionTotal": len(resources)}, "resources": list(resources)}

    client.put_policy(kid, guid, policies({"type": "application/vnd.ibm.kms.policy+json",
                                           "rotation": {"enabled": True, "interval_month": 3}}),
                      policy="rotation")
    got = client.get_policy(kid, guid, policy="rotation").get_result()["resources"]
    assert got[0]["rotation"]["interval_month"] == 3
    with pytest.raises(ApiException) as e:
        client.put_policy(kid, guid, policies({"dualAuthDelete": {"enabled": True}}))
    assert e.value.status_code == 501

    client.put_instance_policy(guid, policies({"policy_type": "metrics", "policy_data": {"enabled": True}}),
                               policy="metrics")
    got = client.get_instance_policy(guid, policy="metrics").get_result()["resources"]
    assert got[0]["policy_data"] == {"enabled": True}
