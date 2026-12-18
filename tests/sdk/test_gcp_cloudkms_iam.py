# verifies(L2): gcp/cloudkms: projects.locations.keyRings.getIamPolicy, projects.locations.keyRings.setIamPolicy
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.getIamPolicy, projects.locations.keyRings.cryptoKeys.setIamPolicy
import pytest
import requests

from conftest import start

LOC = "projects/kmsiam/locations/global"


@pytest.fixture(scope="module")
def url():
    yield from start()


def check(url, resource):
    api = f"{url}/v1/{resource}"
    empty = requests.get(f"{api}:getIamPolicy").json()
    assert empty["version"] == 1 and "bindings" not in empty and empty["etag"]

    bindings = [{"role": "roles/cloudkms.cryptoKeyEncrypter", "members": ["user:dev@example.com"]}]
    saved = requests.post(f"{api}:setIamPolicy", json={"policy": {"bindings": bindings, "etag": empty["etag"]}}).json()
    assert saved["bindings"] == bindings and saved["etag"] != empty["etag"]
    assert requests.get(f"{api}:getIamPolicy").json() == saved

    stale = requests.post(f"{api}:setIamPolicy", json={"policy": {"bindings": [], "etag": empty["etag"]}})
    assert stale.status_code == 409 and stale.json()["error"]["status"] == "ABORTED"
    assert requests.get(f"{api}:getIamPolicy").json()["bindings"] == bindings

    # An unprivileged caller holds none of the requested permissions.
    assert requests.post(f"{api}:testIamPermissions", json={"permissions": ["cloudkms.cryptoKeys.get"]}).json() == {}

    gone = f"{api}-missing"
    for call in (requests.get(f"{gone}:getIamPolicy"),
                 requests.post(f"{gone}:setIamPolicy", json={"policy": {}}),
                 requests.post(f"{gone}:testIamPermissions", json={"permissions": ["x.y.z"]})):
        assert call.status_code == 404 and call.json()["error"]["status"] == "NOT_FOUND"


def test_key_ring_and_crypto_key_policies(url):
    requests.post(f"{url}/v1/{LOC}/keyRings", params={"keyRingId": "ring"}, json={})
    ring = f"{LOC}/keyRings/ring"
    requests.post(f"{url}/v1/{ring}/cryptoKeys", params={"cryptoKeyId": "key"}, json={"purpose": "ENCRYPT_DECRYPT"})
    check(url, ring)
    check(url, f"{ring}/cryptoKeys/key")
