# verifies(L2): gcp/artifactregistry: projects.locations.repositories.testIamPermissions
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import artifactregistry_v1 as ar
from google.iam.v1 import iam_policy_pb2, policy_pb2

PARENT = "projects/arperm/locations/us-central1"


@pytest.fixture
def client(mcle):
    return ar.ArtifactRegistryClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


def test_repository_permissions(client):
    client.create_repository(
        parent=PARENT, repository_id="perm", repository=ar.Repository(format_=ar.Repository.Format.DOCKER)).result()
    name = f"{PARENT}/repositories/perm"
    asked = ["artifactregistry.repositories.get", "artifactregistry.repositories.delete"]

    client.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
        resource=name, policy=policy_pb2.Policy(bindings=[
            policy_pb2.Binding(role="roles/viewer", members=["allUsers"])])))
    held = client.test_iam_permissions(request={"resource": name, "permissions": asked})
    assert list(held.permissions) == ["artifactregistry.repositories.get"]

    with pytest.raises(ex.NotFound):
        client.test_iam_permissions(request={"resource": f"{PARENT}/repositories/none", "permissions": asked})
