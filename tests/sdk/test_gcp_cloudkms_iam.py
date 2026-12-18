# verifies(L2): gcp/cloudkms: projects.locations.keyRings.getIamPolicy, projects.locations.keyRings.setIamPolicy
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.cryptoKeys.getIamPolicy, projects.locations.keyRings.cryptoKeys.setIamPolicy
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import kms
from google.iam.v1 import iam_policy_pb2, policy_pb2

from conftest import start

LOC = "projects/kmsiam/locations/global"


@pytest.fixture(scope="module")
def url():
    yield from start()


def check(c, resource):
    empty = c.get_iam_policy(request={"resource": resource})
    assert empty.version == 1 and not empty.bindings and empty.etag

    binding = policy_pb2.Binding(role="roles/cloudkms.cryptoKeyEncrypter", members=["user:dev@example.com"])
    saved = c.set_iam_policy(
        request=iam_policy_pb2.SetIamPolicyRequest(
            resource=resource, policy=policy_pb2.Policy(bindings=[binding], etag=empty.etag)))
    assert list(saved.bindings) == [binding] and saved.etag != empty.etag
    assert c.get_iam_policy(request={"resource": resource}) == saved

    with pytest.raises(ex.Conflict):
        c.set_iam_policy(
            request=iam_policy_pb2.SetIamPolicyRequest(resource=resource, policy=policy_pb2.Policy(etag=empty.etag)))
    assert list(c.get_iam_policy(request={"resource": resource}).bindings) == [binding]

    gone = f"{resource}-missing"
    with pytest.raises(ex.NotFound):
        c.get_iam_policy(request={"resource": gone})
    with pytest.raises(ex.NotFound):
        c.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(resource=gone, policy=policy_pb2.Policy()))


def test_key_ring_and_crypto_key_policies(url):
    c = kms.KeyManagementServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))
    c.create_key_ring(request={"parent": LOC, "key_ring_id": "ring", "key_ring": {}})
    ring = f"{LOC}/keyRings/ring"
    c.create_crypto_key(request={"parent": ring, "crypto_key_id": "key",
                                 "crypto_key": {"purpose": kms.CryptoKey.CryptoKeyPurpose.ENCRYPT_DECRYPT}})
    check(c, ring)
    check(c, f"{ring}/cryptoKeys/key")
