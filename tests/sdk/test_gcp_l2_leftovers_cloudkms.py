# verifies(L2): gcp/cloudkms: projects.locations.keyRings.testIamPermissions, projects.locations.keyRings.cryptoKeys.testIamPermissions
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import kms
from google.iam.v1 import iam_policy_pb2, policy_pb2

LOC = "projects/kmsperm/locations/global"


@pytest.fixture
def client(mcle):
    return kms.KeyManagementServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


def check(c, resource):
    binding = policy_pb2.Binding(role="roles/viewer", members=["allUsers"])
    c.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
        resource=resource, policy=policy_pb2.Policy(bindings=[binding])))
    held = c.test_iam_permissions(request={
        "resource": resource,
        "permissions": ["cloudkms.cryptoKeys.get", "cloudkms.cryptoKeys.delete"]})
    assert list(held.permissions) == ["cloudkms.cryptoKeys.get"]

    with pytest.raises(ex.NotFound):
        c.test_iam_permissions(request={"resource": f"{resource}-missing", "permissions": ["cloudkms.cryptoKeys.get"]})


def test_key_ring_and_crypto_key_permissions(client):
    client.create_key_ring(request={"parent": LOC, "key_ring_id": "permring", "key_ring": {}})
    ring = f"{LOC}/keyRings/permring"
    client.create_crypto_key(request={"parent": ring, "crypto_key_id": "k",
                                      "crypto_key": {"purpose": kms.CryptoKey.CryptoKeyPurpose.ENCRYPT_DECRYPT}})
    check(client, ring)
    check(client, f"{ring}/cryptoKeys/k")
