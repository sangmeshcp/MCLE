"""Object and default object ACLs."""
# verifies(L2): gcp/storage: objectAccessControls.list, objectAccessControls.get, objectAccessControls.insert, objectAccessControls.patch, objectAccessControls.update, objectAccessControls.delete
# verifies(L2): gcp/storage: defaultObjectAccessControls.list, defaultObjectAccessControls.get, defaultObjectAccessControls.insert, defaultObjectAccessControls.patch, defaultObjectAccessControls.update, defaultObjectAccessControls.delete
import base64
import json
import pathlib
import uuid

import httplib2
import pytest
import requests
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "storage.v1.json"


def api(url):
    return build_from_document(SPEC.read_text(), http=httplib2.Http(),
                               client_options={"api_endpoint": f"{url}/storage/v1/"})


@pytest.fixture
def client(mcle):
    return storage.Client(project="p1", credentials=AnonymousCredentials(),
                          client_options={"api_endpoint": mcle})


def roles(acl):
    return {e["entity"]: e["role"] for e in acl}


def test_object_acl(client, mcle):
    name = "acl-" + uuid.uuid4().hex[:8]
    bucket = client.create_bucket(name)
    number = str(bucket.project_number)
    blob = bucket.blob("dir/a.txt")
    blob.upload_from_string(b"a")
    defaults = {f"project-owners-{number}": "OWNER", f"project-editors-{number}": "OWNER",
                f"project-viewers-{number}": "READER"}
    blob.acl.reload()
    assert roles(blob.acl) == defaults

    blob.acl.all().grant_read()
    blob.acl.save()
    blob.acl.reload()
    assert roles(blob.acl) == {**defaults, "allUsers": "READER"}
    blob.reload()
    assert blob.metageneration == 2

    acls = api(mcle).objectAccessControls()
    on = {"bucket": name, "object": "dir/a.txt"}
    made = acls.insert(**on, body={"entity": "user-a@example.com", "role": "READER"}).execute()
    assert made["email"] == "a@example.com" and made["generation"] == str(blob.generation)
    assert acls.patch(**on, entity="user-a@example.com", body={"role": "OWNER"}).execute()["role"] == "OWNER"
    put = {"entity": "user-a@example.com", "role": "READER"}
    assert acls.update(**on, entity="user-a@example.com", body=put).execute()["role"] == "READER"
    team = acls.get(**on, entity=f"project-viewers-{number}").execute()
    assert team["projectTeam"] == {"team": "viewers", "projectNumber": number}
    assert acls.delete(**on, entity="user-a@example.com").execute() == ""
    for call in [acls.get(**on, entity="user-a@example.com"), acls.delete(**on, entity="user-a@example.com")]:
        with pytest.raises(HttpError) as e:
            call.execute()
        assert e.value.resp.status == 404
    with pytest.raises(HttpError) as e:
        acls.insert(**on, body={"entity": "user-a@example.com", "role": "WRITER"}).execute()
    assert e.value.resp.status == 400

    # A rewrite takes the bucket's default, not the source's ACL.
    copy = bucket.copy_blob(blob, bucket, "b.txt")
    copy.acl.reload()
    assert roles(copy.acl) == defaults
    private = bucket.blob("c.txt")
    private.upload_from_string(b"c", predefined_acl="publicRead")
    private.acl.reload()
    assert roles(private.acl) == {"allUsers": "READER"}
    assert "acl" not in requests.get(f"{mcle}/storage/v1/b/{name}/o/c.txt").json()


def test_default_object_acl(client, mcle):
    name = "dacl-" + uuid.uuid4().hex[:8]
    bucket = client.create_bucket(name)
    number = str(bucket.project_number)
    bucket.default_object_acl.reload()
    assert len(roles(bucket.default_object_acl)) == 3

    acls = api(mcle).defaultObjectAccessControls()
    acls.insert(bucket=name, body={"entity": "allUsers", "role": "READER"}).execute()
    assert acls.get(bucket=name, entity="allUsers").execute()["role"] == "READER"
    assert acls.patch(bucket=name, entity="allUsers", body={"role": "OWNER"}).execute()["role"] == "OWNER"
    body = {"entity": "allUsers", "role": "READER"}
    acls.update(bucket=name, entity="allUsers", body=body).execute()
    assert len(acls.list(bucket=name).execute()["items"]) == 4
    blob = bucket.blob("new.txt")
    blob.upload_from_string(b"n")
    blob.acl.reload()
    assert roles(blob.acl)["allUsers"] == "READER"
    acls.delete(bucket=name, entity="allUsers").execute()
    with pytest.raises(HttpError) as e:
        acls.get(bucket=name, entity="allUsers").execute()
    assert e.value.resp.status == 404

    # The whole list, as `bucket.default_object_acl.save` writes it.
    bucket.default_object_acl.clear()
    assert list(bucket.default_object_acl) == []
    bare = bucket.blob("bare.txt")
    bare.upload_from_string(b"x")
    bare.acl.reload()
    assert list(bare.acl) == []
    bucket.default_object_acl.save_predefined("projectPrivate")
    assert f"project-owners-{number}" in roles(bucket.default_object_acl)


def test_uniform_access_refuses_acls(client):
    bucket = client.bucket("ubla-" + uuid.uuid4().hex[:8])
    bucket.iam_configuration.uniform_bucket_level_access_enabled = True
    bucket.create()
    blob = bucket.blob("a")
    blob.upload_from_string(b"a")
    for call in [blob.acl.reload, bucket.default_object_acl.reload,
                 lambda: blob.upload_from_string(b"a", predefined_acl="publicRead")]:
        with pytest.raises(ex.BadRequest):
            call()


def test_allow_and_deny():
    emulator = start({"MCLE_IAM": "enforce"})
    url = next(emulator)
    try:
        project = "acl" + uuid.uuid4().hex[:8]
        part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")
        email = f"admin@{project}.iam.gserviceaccount.com"
        token = f"{part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"
        bearer = {"authorization": f"Bearer {token}"}
        requests.post(f"{url}/v1/projects/{project}:setIamPolicy", timeout=30, headers=bearer, json={"policy": {
            "bindings": [{"role": "roles/storage.admin", "members": [f"serviceAccount:{email}"]}]}}).raise_for_status()
        base = f"{url}/storage/v1/b"
        requests.post(f"{base}?project={project}", json={"name": project}, headers=bearer).raise_for_status()
        requests.post(f"{url}/upload/storage/v1/b/{project}/o?uploadType=media&name=o", data=b"x",
                      headers=bearer).raise_for_status()
        for path in [f"{base}/{project}/o/o/acl", f"{base}/{project}/defaultObjectAcl"]:
            assert requests.get(path).status_code == 403, path
            assert requests.post(path, json={"entity": "allUsers", "role": "READER"}).status_code == 403, path
            assert requests.get(path, headers=bearer).status_code == 200, path
        owner = requests.get(f"{base}/{project}/o/o?projection=full", headers=bearer).json()
        assert owner["owner"]["entity"] == f"user-{email}"
        refused = requests.delete(f"{base}/{project}/o/o/acl/user-{email}", headers=bearer)
        assert refused.status_code == 400, refused.text
    finally:
        next(emulator, None)
