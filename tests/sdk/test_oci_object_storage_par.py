# verifies(L2): oci/objectstorage: CreatePreauthenticatedRequest, GetPreauthenticatedRequest, ListPreauthenticatedRequests, DeletePreauthenticatedRequest
# verifies(L2): oci/objectstorage: GetObjectViaPar, HeadObjectViaPar, PutObjectViaPar, ListObjectsViaPar
# verifies(L2): oci/objectstorage: UpdateObjectStorageTier, RestoreObjects, BatchDeleteObjects, GetNamespaceMetadata, UpdateNamespaceMetadata
import datetime

import oci
import pytest
import requests

from test_oci_iam import TENANCY
from test_oci_iam_compartments import Tenant, enforce

M = oci.object_storage.models
COMP = "ocid1.compartment.oc1..c"


@pytest.fixture
def os_client(mcle, tmp_path):
    t = Tenant(mcle, tmp_path)
    return oci.object_storage.ObjectStorageClient(t.cfg, signer=t.admin, service_endpoint=mcle), t, mcle


def bucket(client, ns, name, **kw):
    client.create_bucket(ns, M.CreateBucketDetails(name=name, compartment_id=COMP, **kw))


def error(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status, e.value.code


def later(**kw):
    return datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(**kw)


def par(c, ns, b, access, **kw):
    return c.create_preauthenticated_request(ns, b, M.CreatePreauthenticatedRequestDetails(
        name=access, access_type=access, time_expires=later(hours=1), **kw)).data


def test_pre_authenticated_requests(os_client):
    c, _, base = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "shared")
    c.put_object(ns, "shared", "dir/a b.txt", b"hello")
    c.put_object(ns, "shared", "other", b"secret")

    read = par(c, ns, "shared", "ObjectRead", object_name="dir/a b.txt")
    assert read.full_path == base + read.access_uri and read.access_uri.startswith("/p/")
    got = requests.get(read.full_path)
    assert got.status_code == 200 and got.content == b"hello"
    assert requests.head(read.full_path).headers["content-length"] == "5"
    assert requests.get(read.full_path.rsplit("/o/", 1)[0] + "/o/other").status_code == 404
    assert requests.put(read.full_path, data=b"x").status_code == 404

    write = par(c, ns, "shared", "ObjectWrite", object_name="upload.json")
    assert requests.put(write.full_path, data=b'{"not parsed').status_code == 200
    assert c.get_object(ns, "shared", "upload.json").data.content == b'{"not parsed'
    assert requests.get(write.full_path).status_code == 404

    anyp = par(c, ns, "shared", "AnyObjectReadWrite", object_name="dir/", bucket_listing_action="ListObjects")
    assert requests.put(anyp.full_path + "dir/new", data=b"n").status_code == 200
    assert requests.get(anyp.full_path + "other").status_code == 404
    names = [o["name"] for o in requests.get(anyp.full_path).json()["objects"]]
    assert names == ["dir/a b.txt", "dir/new"]

    assert c.get_preauthenticated_request(ns, "shared", read.id).data.access_type == "ObjectRead"
    assert {p.id for p in c.list_preauthenticated_requests(ns, "shared").data} == {read.id, write.id, anyp.id}
    c.delete_preauthenticated_request(ns, "shared", read.id)
    assert requests.get(read.full_path).status_code == 404
    assert error(c.get_preauthenticated_request, ns, "shared", read.id)[0] == 404
    assert error(c.create_preauthenticated_request, ns, "shared", M.CreatePreauthenticatedRequestDetails(
        name="old", access_type="AnyObjectRead", time_expires=later(hours=-1)))[0] == 400


def test_storage_tiers_and_restore(os_client):
    c, _, _ = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "cold", storage_tier="Archive")
    c.put_object(ns, "cold", "o", b"data")
    head = c.head_object(ns, "cold", "o").headers
    assert head["storage-tier"] == "Archive" and head["archival-state"] == "Archived"
    assert error(c.get_object, ns, "cold", "o") == (409, "NotRestored")
    c.restore_objects(ns, "cold", M.RestoreObjectsDetails(object_name="o", hours=2))
    assert c.get_object(ns, "cold", "o").data.content == b"data"
    assert c.head_object(ns, "cold", "o").headers["time-of-archival"]
    assert c.list_objects(ns, "cold", fields="storageTier,archivalState").data.objects[0].archival_state == "Restored"

    bucket(c, ns, "warm")
    c.put_object(ns, "warm", "o", b"data", storage_tier="InfrequentAccess")
    assert c.head_object(ns, "warm", "o").headers["storage-tier"] == "InfrequentAccess"
    c.update_object_storage_tier(ns, "warm", M.UpdateObjectStorageTierDetails(object_name="o", storage_tier="Archive"))
    assert error(c.get_object, ns, "warm", "o") == (409, "NotRestored")
    assert error(c.update_object_storage_tier, ns, "warm", M.UpdateObjectStorageTierDetails(
        object_name="o", storage_tier="Standard"))[0] == 409
    assert error(c.restore_objects, ns, "warm", M.RestoreObjectsDetails(object_name="missing"))[0] == 404


def test_bulk_delete_and_namespace_metadata(os_client):
    c, _, _ = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "bulk")
    for name in ["a", "b"]:
        c.put_object(ns, "bulk", name, b"1")
    res = c.batch_delete_objects(ns, "bulk", M.BatchDeleteObjectsDetails(objects=[
        M.BatchDeleteObjectIdentifier(object_name="a"), M.BatchDeleteObjectIdentifier(object_name="b", if_match="no"),
        M.BatchDeleteObjectIdentifier(object_name="gone")])).data
    assert [d.object_name for d in res.deleted] == ["a"]
    assert [(f.object_name, f.status_code) for f in res.failed] == [("b", 412), ("gone", 404)]

    assert c.get_namespace_metadata(ns).data.default_s3_compartment_id
    c.update_namespace_metadata(ns, M.UpdateNamespaceMetadataDetails(default_s3_compartment_id=COMP))
    assert c.get_namespace_metadata(ns).data.default_s3_compartment_id == COMP


def test_enforced(os_client):
    c, t, mcle = os_client
    ns = c.get_namespace().data
    bucket(c, ns, "locked")
    c.put_object(ns, "locked", "o", b"1")
    url = par(c, ns, "locked", "ObjectRead", object_name="o").full_path
    nobody = oci.object_storage.ObjectStorageClient(
        t.cfg, signer=t.principal("nobody", "Allow group {group} to inspect buckets in tenancy")[1],
        service_endpoint=mcle)
    enforce(mcle)
    try:
        assert error(nobody.create_preauthenticated_request, ns, "locked", M.CreatePreauthenticatedRequestDetails(
            name="n", access_type="AnyObjectRead", time_expires=later(hours=1)))[0] == 404
        assert nobody.list_buckets(ns, COMP).data
        assert error(nobody.restore_objects, ns, "locked", M.RestoreObjectsDetails(object_name="o"))[0] == 404
        # The URL itself is the grant.
        assert requests.get(url).content == b"1"
    finally:
        enforce(mcle, "audit")
