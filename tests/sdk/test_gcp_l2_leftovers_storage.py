# verifies(L2): gcp/storage: buckets.testIamPermissions
import pytest
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage


@pytest.fixture
def client(mcle):
    return storage.Client(project="p1", credentials=AnonymousCredentials(),
                          client_options={"api_endpoint": mcle})


def test_bucket_test_iam_permissions(client):
    bucket = client.create_bucket("gcs-perm-a")
    asked = ["storage.objects.get", "storage.buckets.delete"]

    policy = bucket.get_iam_policy(requested_policy_version=3)
    policy.bindings.append({"role": "roles/storage.objectViewer", "members": {"allUsers"}})
    bucket.set_iam_policy(policy)
    assert bucket.test_iam_permissions(asked) == ["storage.objects.get"]
    assert bucket.test_iam_permissions([]) == []

    with pytest.raises(ex.NotFound):
        client.bucket("gcs-perm-missing").test_iam_permissions(asked)
