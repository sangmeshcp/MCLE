# verifies(L2): gcp/cloudfunctions: projects.locations.functions.getIamPolicy, projects.locations.functions.setIamPolicy, projects.locations.functions.testIamPermissions
# verifies(L2): gcp/cloudfunctions: projects.locations.functions.generateDownloadUrl
import io
import uuid
import zipfile

import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import functions_v2
from google.iam.v1 import iam_policy_pb2, policy_pb2

SRC = "import functions_framework\n\n@functions_framework.http\ndef hello(request):\n    return 'ok'\n"


@pytest.fixture
def deployed(mcle):
    c = functions_v2.FunctionServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    parent = f"projects/p{uuid.uuid4().hex[:6]}/locations/us-central1"
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        z.writestr("main.py", SRC)
    up = c.generate_upload_url(request={"parent": parent})
    assert requests.put(up.upload_url, data=buf.getvalue(), headers={"content-type": "application/zip"}).ok
    fn = c.create_function(parent=parent, function_id="hello", function={
        "build_config": {"runtime": "python312", "entry_point": "hello",
                         "source": {"storage_source": up.storage_source}},
    }).result()
    return c, parent, fn


def test_function_iam(deployed):
    c, parent, fn = deployed
    empty = c.get_iam_policy(request={"resource": fn.name})
    assert not empty.bindings and empty.etag

    binding = policy_pb2.Binding(role="roles/viewer", members=["allUsers"])
    saved = c.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
        resource=fn.name, policy=policy_pb2.Policy(bindings=[binding], etag=empty.etag)))
    assert list(saved.bindings) == [binding] and saved.etag != empty.etag
    assert c.get_iam_policy(request={"resource": fn.name}) == saved

    held = c.test_iam_permissions(request={
        "resource": fn.name,
        "permissions": ["cloudfunctions.functions.get", "cloudfunctions.functions.delete"]})
    assert list(held.permissions) == ["cloudfunctions.functions.get"]

    with pytest.raises(ex.Conflict):
        c.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(
            resource=fn.name, policy=policy_pb2.Policy(etag=empty.etag)))

    gone = f"{parent}/functions/missing"
    with pytest.raises(ex.NotFound):
        c.get_iam_policy(request={"resource": gone})
    with pytest.raises(ex.NotFound):
        c.set_iam_policy(request=iam_policy_pb2.SetIamPolicyRequest(resource=gone, policy=policy_pb2.Policy()))
    with pytest.raises(ex.NotFound):
        c.test_iam_permissions(request={"resource": gone, "permissions": ["cloudfunctions.functions.get"]})


def test_generate_download_url(deployed):
    c, parent, fn = deployed
    out = c.generate_download_url(request={"name": fn.name})
    assert out.download_url.endswith(f"/v2/{fn.name}:download")
    with pytest.raises(ex.NotFound):
        c.generate_download_url(request={"name": f"{parent}/functions/missing"})
