# verifies(L2): gcp/storage: objects.restore, objects.bulkRestore, objects.move, buckets.restore, buckets.lockRetentionPolicy, buckets.getStorageLayout
# verifies(L2): gcp/storage: managedFolders.insert, managedFolders.get, managedFolders.list, managedFolders.delete
# verifies(L2): gcp/storage: managedFolders.getIamPolicy, managedFolders.setIamPolicy, managedFolders.testIamPermissions
# verifies(L2): gcp/storage: folders.insert, folders.get, folders.list, folders.delete, folders.rename, buckets.operations.get, buckets.operations.list
# verifies(L2): gcp/storage: projects.hmacKeys.create, projects.hmacKeys.get, projects.hmacKeys.list, projects.hmacKeys.update, projects.hmacKeys.delete
import datetime
import uuid

import pytest
import requests
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage
from googleapiclient.discovery import build

from conftest import start


def client_for(url):
    return storage.Client(project="p1", credentials=AnonymousCredentials(), client_options={"api_endpoint": url})


@pytest.fixture
def client(mcle):
    return client_for(mcle)


@pytest.fixture
def api(mcle):
    return build("storage", "v1", client_options={"api_endpoint": mcle}, credentials=AnonymousCredentials(), static_discovery=True)


def name():
    return "prot-" + uuid.uuid4().hex[:10]


def test_soft_delete_and_restore(client):
    bucket = client.create_bucket(name())
    blob = bucket.blob("a.txt")
    blob.upload_from_string("one")
    generation = blob.generation
    blob.delete()
    assert list(client.list_blobs(bucket)) == []
    gone = list(client.list_blobs(bucket, soft_deleted=True))
    assert [(b.name, b.generation) for b in gone] == [("a.txt", generation)]
    assert gone[0].soft_delete_time and gone[0].hard_delete_time > gone[0].soft_delete_time
    assert bucket.get_blob("a.txt", soft_deleted=True, generation=generation).size == 3
    restored = bucket.restore_blob("a.txt", generation=generation)
    assert restored.download_as_bytes() == b"one" and restored.generation != generation

    restored.delete()
    bucket.delete()
    with pytest.raises(ex.NotFound):
        client.get_bucket(bucket.name)
    held = [b for b in client.list_buckets(soft_deleted=True) if b.name == bucket.name]
    assert len(held) == 1
    back = client.restore_bucket(bucket.name, held[0].generation)
    assert back.name == bucket.name and client.get_bucket(bucket.name)


def test_holds_and_retention(client):
    bucket = client.create_bucket(name())
    blob = bucket.blob("h")
    blob.upload_from_string("x")
    blob.temporary_hold = True
    blob.patch()
    with pytest.raises(ex.Forbidden):
        blob.delete()
    with pytest.raises(ex.Forbidden):
        bucket.blob("h").upload_from_string("y")
    blob.temporary_hold = False
    blob.patch()
    blob.delete()

    bucket.retention_period = 3600
    bucket.patch()
    kept = bucket.blob("r")
    kept.upload_from_string("x")
    kept.reload()
    assert kept.retention_expiration_time > datetime.datetime.now(datetime.timezone.utc)
    with pytest.raises(ex.Forbidden):
        kept.delete()
    bucket.lock_retention_policy()
    bucket.reload()
    assert bucket.retention_policy_locked
    bucket.retention_period = 60
    with pytest.raises(ex.Forbidden):
        bucket.patch()


def test_object_retention(client):
    bucket = client.bucket(name())
    client.create_bucket(bucket, enable_object_retention=True)
    blob = bucket.blob("o")
    blob.upload_from_string("x")
    until = datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(hours=1)
    blob.retention.mode = "Unlocked"
    blob.retention.retain_until_time = until
    blob.patch()
    with pytest.raises(ex.Forbidden):
        blob.delete()
    blob.retention.retain_until_time = None
    blob.retention.mode = None
    blob.patch(override_unlocked_retention=True)
    blob.delete()


def test_move_and_bulk_restore(mcle, client, api):
    bucket = client.create_bucket(name())
    bucket.blob("src").upload_from_string("data")
    moved = bucket.move_blob(bucket.blob("src"), "dst") if hasattr(bucket, "move_blob") else None
    if moved is None:
        api.objects().move(bucket=bucket.name, sourceObject="src", destinationObject="dst").execute()
    assert [b.name for b in client.list_blobs(bucket)] == ["dst"]
    bucket.blob("dst").delete()
    op = api.objects().bulkRestore(bucket=bucket.name, body={}).execute()
    assert op["done"] and op["response"]["totalRestored"] >= 1
    assert bucket.blob("dst").download_as_bytes() == b"data"
    operation_id = op["name"].rsplit("/", 1)[1]
    got = requests.get(f"{mcle}/storage/v1/b/{bucket.name}/operations/{operation_id}", timeout=30).json()
    assert got["done"]
    assert requests.get(f"{mcle}/storage/v1/b/{bucket.name}/operations", timeout=30).json()["operations"]


def uniform(client, **kw):
    bucket = client.bucket(name())
    bucket.iam_configuration.uniform_bucket_level_access_enabled = True
    for k, v in kw.items():
        setattr(bucket, k, v)
    return client.create_bucket(bucket)


def test_managed_folders(client, api):
    bucket = uniform(client)
    folders = api.managedFolders()
    made = folders.insert(bucket=bucket.name, body={"name": "team/"}).execute()
    assert made["name"] == "team/"
    assert folders.get(bucket=bucket.name, managedFolder="team/").execute()["id"]
    assert [f["name"] for f in folders.list(bucket=bucket.name).execute()["items"]] == ["team/"]
    policy = {"bindings": [{"role": "roles/storage.objectViewer", "members": ["allUsers"]}]}
    folders.setIamPolicy(bucket=bucket.name, managedFolder="team/", body=policy).execute()
    assert folders.getIamPolicy(bucket=bucket.name, managedFolder="team/").execute()["bindings"]
    held = folders.testIamPermissions(bucket=bucket.name, managedFolder="team/", permissions=["storage.objects.get"]).execute()
    assert held["permissions"] == ["storage.objects.get"]
    bucket.blob("team/x").upload_from_string("x")
    with pytest.raises(Exception, match="not empty"):
        folders.delete(bucket=bucket.name, managedFolder="team/").execute()
    folders.delete(bucket=bucket.name, managedFolder="team/", allowNonEmpty=True).execute()


def test_hierarchical_folders(client, api):
    bucket = uniform(client, hierarchical_namespace_enabled=True)
    folders = api.folders()
    folders.insert(bucket=bucket.name, body={"name": "a/b/"}, recursive=True).execute()
    bucket.blob("a/b/o").upload_from_string("x")
    assert [f["name"] for f in folders.list(bucket=bucket.name).execute()["items"]] == ["a/", "a/b/"]
    assert api.buckets().getStorageLayout(bucket=bucket.name).execute()["hierarchicalNamespace"]["enabled"]
    op = folders.rename(bucket=bucket.name, sourceFolder="a/", destinationFolder="z/").execute()
    assert op["done"] and op["response"]["name"] == "z/"
    assert folders.get(bucket=bucket.name, folder="z/b/").execute()
    assert [b.name for b in client.list_blobs(bucket)] == ["z/b/o"]
    with pytest.raises(Exception, match="not empty"):
        folders.delete(bucket=bucket.name, folder="z/b/").execute()
    bucket.blob("z/b/o").delete()
    folders.delete(bucket=bucket.name, folder="z/b/").execute()


def test_hmac_keys(client):
    email = f"hmac@p1.iam.gserviceaccount.com"
    key, secret = client.create_hmac_key(service_account_email=email)
    assert len(secret) == 40 and key.access_id.startswith("GOOG")
    assert client.get_hmac_key_metadata(key.access_id).state == "ACTIVE"
    assert key.access_id in [k.access_id for k in client.list_hmac_keys(service_account_email=email)]
    with pytest.raises(ex.BadRequest):
        key.delete()
    key.state = "INACTIVE"
    key.update()
    key.delete()
    assert key.access_id not in [k.access_id for k in client.list_hmac_keys()]


@pytest.fixture
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_hmac_key_names_the_caller(enforced):
    admin = build("storage", "v1", client_options={"api_endpoint": enforced}, credentials=AnonymousCredentials(), static_discovery=True)
    with pytest.raises(Exception):
        admin.projects().hmacKeys().create(projectId="p1", serviceAccountEmail="a@p1.iam.gserviceaccount.com").execute()
    url = f"{enforced}/b/anything"
    signed = {"authorization": "GOOG4-HMAC-SHA256 Credential=GOOG1UNKNOWN/20260101/auto/storage/goog4_request, Signature=0"}
    assert requests.get(f"{enforced}/storage/v1{url[len(enforced):]}", headers=signed, timeout=30).status_code in (401, 403, 404)
