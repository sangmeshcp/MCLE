# verifies(L2): gcp/cloudtasks: projects.locations.queues.tasks.buffer
# verifies(L2): gcp/cloudkms: projects.locations.keyRings.importJobs.getIamPolicy, projects.locations.keyRings.importJobs.setIamPolicy, projects.locations.keyRings.importJobs.testIamPermissions
import uuid

import pytest
from google.auth.credentials import AnonymousCredentials
from google.cloud import kms
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError


def test_buffer_a_task(mcle):
    api = build("cloudtasks", "v2", client_options={"api_endpoint": mcle}, credentials=AnonymousCredentials(), static_discovery=True)
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    queues = api.projects().locations().queues()
    plain = queues.create(parent=parent, body={"name": f"{parent}/queues/plain"}).execute()["name"]
    target = {"uriOverride": {"host": "127.0.0.1", "port": "9", "scheme": "HTTP", "pathOverride": {"path": "/in"}}}
    queue = queues.create(parent=parent, body={"name": f"{parent}/queues/q", "httpTarget": target}).execute()["name"]
    queues.pause(name=queue, body={}).execute()
    made = queues.tasks().buffer(queue=queue, taskId="t1", body={"data": "x"}).execute()["task"]
    assert made["name"] == f"{queue}/tasks/t1" and made["httpRequest"]["url"] == "http://127.0.0.1:9/in"
    with pytest.raises(HttpError) as e:
        queues.tasks().buffer(queue=plain, taskId="t2", body={}).execute()
    assert e.value.resp.status == 400


def test_import_job_policy(mcle):
    client = kms.KeyManagementServiceClient(transport="rest", credentials=AnonymousCredentials(), client_options={"api_endpoint": mcle})
    ring = client.create_key_ring(parent=f"projects/p{uuid.uuid4().hex[:8]}/locations/global", key_ring_id="r", key_ring={})
    job = client.create_import_job(parent=ring.name, import_job_id="j", import_job={"import_method": "RSA_OAEP_3072_SHA256", "protection_level": "SOFTWARE"})
    assert not client.get_iam_policy(request={"resource": job.name}).bindings
    client.set_iam_policy(request={"resource": job.name, "policy": {"bindings": [{"role": "roles/owner", "members": ["allUsers"]}]}})
    assert client.get_iam_policy(request={"resource": job.name}).bindings
    assert client.test_iam_permissions(request={"resource": job.name, "permissions": ["cloudkms.importJobs.get"]}).permissions
