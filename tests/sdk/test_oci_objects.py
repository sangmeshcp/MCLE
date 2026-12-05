# verifies(L2): oci/objectstorage: PutObject, GetObject, HeadObject, DeleteObject, ListObjects, ListObjectVersions, RenameObject
# verifies(L2): oci/objectstorage: CreateMultipartUpload, UploadPart, CommitMultipartUpload, AbortMultipartUpload
# verifies(L2): oci/objectstorage: ListMultipartUploads, ListMultipartUploadParts
import base64
import hashlib
import io

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
COMP = "ocid1.compartment.oc1..c"
M = oci.object_storage.models


@pytest.fixture
def client(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.object_storage.ObjectStorageClient(cfg, signer=signer, service_endpoint=mcle)


def error(fn, *a, **kw):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        fn(*a, **kw)
    return e.value.status, e.value.code


def test_objects_conditions_ranges_and_listing(client):
    ns = client.get_namespace().data
    client.create_bucket(ns, M.CreateBucketDetails(name="obj", compartment_id=COMP))
    put = client.put_object(ns, "obj", "dir/a.txt", b"0123456789", content_type="text/plain",
                            opc_meta={"owner": "me"})
    etag = put.headers["etag"]
    assert put.headers["opc-content-md5"] == base64.b64encode(hashlib.md5(b"0123456789").digest()).decode()

    got = client.get_object(ns, "obj", "dir/a.txt", range="bytes=2-4")
    assert got.status == 206 and got.data.content == b"234"
    assert got.headers["content-range"] == "bytes 2-4/10"
    head = client.head_object(ns, "obj", "dir/a.txt")
    assert head.headers["content-length"] == "10" and head.headers["opc-meta-owner"] == "me"
    assert head.headers["content-type"] == "text/plain"
    assert error(client.get_object, ns, "obj", "dir/a.txt", if_match="nope") == (412, "IfMatchFailed")
    assert error(client.put_object, ns, "obj", "dir/a.txt", b"x", if_none_match="*")[0] == 412
    client.put_object(ns, "obj", "dir/a.txt", b"new", if_match=etag)
    assert error(client.get_object, ns, "obj", "missing") == (404, "ObjectNotFound")

    client.put_object(ns, "obj", "dir/sub/b.txt", b"b")
    client.put_object(ns, "obj", "top", b"t")
    top = client.list_objects(ns, "obj", delimiter="/").data
    assert [o.name for o in top.objects] == ["top"] and top.prefixes == ["dir/"]
    first = client.list_objects(ns, "obj", limit=1).data
    assert [o.name for o in first.objects] == ["dir/a.txt"] and first.next_start_with == "dir/sub/b.txt"
    rest = client.list_objects(ns, "obj", start=first.next_start_with).data
    assert [o.name for o in rest.objects] == ["dir/sub/b.txt", "top"]

    client.rename_object(ns, "obj", M.RenameObjectDetails(source_name="top", new_name="renamed"))
    assert client.get_object(ns, "obj", "renamed").data.content == b"t"
    assert error(client.head_object, ns, "obj", "top")[0] == 404

    assert error(client.delete_bucket, ns, "obj") == (409, "BucketNotEmpty")
    for name in ["dir/a.txt", "dir/sub/b.txt", "renamed"]:
        client.delete_object(ns, "obj", name)
    client.delete_bucket(ns, "obj")


def test_versions(client):
    ns = client.get_namespace().data
    client.create_bucket(ns, M.CreateBucketDetails(name="ver", compartment_id=COMP, versioning="Enabled"))
    v1 = client.put_object(ns, "ver", "k", b"one").headers["version-id"]
    v2 = client.put_object(ns, "ver", "k", b"two").headers["version-id"]
    assert v1 != v2
    assert client.get_object(ns, "ver", "k", version_id=v1).data.content == b"one"
    gone = client.delete_object(ns, "ver", "k")
    assert gone.headers["is-delete-marker"] == "true"
    assert error(client.get_object, ns, "ver", "k")[0] == 404
    items = client.list_object_versions(ns, "ver").data.items
    assert [(i.version_id, i.is_delete_marker) for i in items] == [
        (gone.headers["version-id"], True), (v2, False), (v1, False)]
    page = client.list_object_versions(ns, "ver", limit=2)
    assert len(page.data.items) == 2 and page.headers["opc-next-page"]
    client.delete_object(ns, "ver", "k", version_id=gone.headers["version-id"])
    assert client.get_object(ns, "ver", "k").data.content == b"two"


def test_multipart(client):
    ns = client.get_namespace().data
    client.create_bucket(ns, M.CreateBucketDetails(name="mp", compartment_id=COMP))
    up = client.create_multipart_upload(ns, "mp", M.CreateMultipartUploadDetails(
        object="big", content_type="application/x-big", metadata={"opc-meta-k": "v"})).data
    assert up.object == "big" and up.bucket == "mp"
    e1 = client.upload_part(ns, "mp", "big", up.upload_id, 1, b"a" * 100).headers["etag"]
    e2 = client.upload_part(ns, "mp", "big", up.upload_id, 2, b"b" * 10).headers["etag"]
    assert [u.upload_id for u in client.list_multipart_uploads(ns, "mp").data] == [up.upload_id]
    parts = client.list_multipart_upload_parts(ns, "mp", "big", up.upload_id).data
    assert [(p.part_number, p.size) for p in parts] == [(1, 100), (2, 10)]
    done = client.commit_multipart_upload(ns, "mp", "big", up.upload_id, M.CommitMultipartUploadDetails(
        parts_to_commit=[M.CommitMultipartUploadPartDetails(part_num=2, etag=e2),
                         M.CommitMultipartUploadPartDetails(part_num=1, etag=e1)]))
    joined = hashlib.md5(b"a" * 100).digest() + hashlib.md5(b"b" * 10).digest()
    assert done.headers["opc-multipart-md5"] == base64.b64encode(hashlib.md5(joined).digest()).decode() + "-2"
    got = client.get_object(ns, "mp", "big")
    assert got.data.content == b"a" * 100 + b"b" * 10
    assert got.headers["content-type"] == "application/x-big" and got.headers["opc-meta-k"] == "v"

    other = client.create_multipart_upload(ns, "mp", M.CreateMultipartUploadDetails(object="tmp")).data
    client.abort_multipart_upload(ns, "mp", "tmp", other.upload_id)
    assert error(client.list_multipart_upload_parts, ns, "mp", "tmp", other.upload_id)[0] == 404

    # The SDK's UploadManager splits large streams into parts and commits them.
    blob = bytes(range(256)) * 4096
    oci.object_storage.UploadManager(client, allow_parallel_uploads=False).upload_stream(
        ns, "mp", "managed", io.BytesIO(blob), part_size=256 * 1024)
    assert client.get_object(ns, "mp", "managed").data.content == blob
