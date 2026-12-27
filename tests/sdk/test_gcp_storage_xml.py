# verifies(L2): gcp/storage: objects.insert, objects.insert.media, objects.insert.resumable, objects.download, objects.delete
"""Cloud Storage over the XML API and with V4 signed URLs, and IAM judged on an upload's object
name. The signed URLs are made by the official client."""
import base64
import datetime
import hashlib

import pytest
import requests
from conftest import start
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage
from google.oauth2 import service_account

GCS = {"Host": "storage.googleapis.com"}
SIGNER = "signer@p1.iam.gserviceaccount.com"


def client(url):
    return storage.Client(project="p1", credentials=AnonymousCredentials(),
                          client_options={"api_endpoint": url})


def signing_credentials():
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048).private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption())
    return service_account.Credentials.from_service_account_info(
        {"client_email": SIGNER, "private_key": key.decode(), "token_uri": "http://unused"})


def signed(url, bucket, name, method, minutes=5, **kwargs):
    """A V4 signed URL whose host is the emulator's pinned Cloud Storage path."""
    return client(url).bucket(bucket).blob(name).generate_signed_url(
        version="v4", method=method, expiration=datetime.timedelta(minutes=minutes),
        credentials=signing_credentials(), api_access_endpoint=f"{url}/_gcp/storage", **kwargs)


def test_object_requests(mcle):
    gcs = client(mcle)
    bucket = gcs.create_bucket("xml-data")
    url = f"{mcle}/xml-data/dir/a%20b.txt"
    put = requests.put(url, data=b"0123456789", headers={
        **GCS, "content-type": "text/plain", "x-goog-meta-color": "blue", "cache-control": "no-store",
        "content-md5": base64.b64encode(hashlib.md5(b"0123456789").digest()).decode()})
    assert put.status_code == 200 and put.content == b""
    etag = f'"{hashlib.md5(b"0123456789").hexdigest()}"'
    assert put.headers["etag"] == etag

    blob = bucket.get_blob("dir/a b.txt")
    assert blob.content_type == "text/plain" and blob.metadata == {"color": "blue"}
    assert str(blob.generation) == put.headers["x-goog-generation"]

    got = requests.get(url, headers=GCS)
    assert got.content == b"0123456789" and got.headers["etag"] == etag
    assert got.headers["cache-control"] == "no-store" and "last-modified" in got.headers
    part = requests.get(url, headers={**GCS, "range": "bytes=2-4"})
    assert part.status_code == 206 and part.content == b"234"
    head = requests.head(url, headers=GCS)
    assert head.status_code == 200 and head.headers["content-length"] == "10" and head.content == b""

    stale = requests.put(url, data=b"x", headers={**GCS, "x-goog-if-generation-match": "0"})
    assert stale.status_code == 412 and "<Code>PreconditionFailed</Code>" in stale.text
    bad = requests.put(url, data=b"x", headers={
        **GCS, "content-md5": base64.b64encode(hashlib.md5(b"y").digest()).decode()})
    assert bad.status_code == 400 and "<Code>BadDigest</Code>" in bad.text
    assert blob.download_as_bytes() == b"0123456789"

    assert requests.delete(url, headers=GCS).status_code == 204
    gone = requests.get(url, headers=GCS)
    assert gone.status_code == 404 and "<Code>NoSuchKey</Code>" in gone.text
    assert gone.headers["content-type"].startswith("application/xml")
    nowhere = requests.put(f"{mcle}/no-such-bucket/a", data=b"x", headers=GCS)
    assert "<Code>NoSuchBucket</Code>" in nowhere.text
    with pytest.raises(ex.NotFound):
        blob.reload()


def test_signed_urls(mcle):
    client(mcle).create_bucket("xml-signed")
    put = signed(mcle, "xml-signed", "report.csv", "PUT", content_type="text/csv")
    assert requests.put(put, data=b"a,b", headers={"content-type": "text/csv"}).status_code == 200
    get = signed(mcle, "xml-signed", "report.csv", "GET",
                 response_disposition="attachment; filename=r.csv", response_type="text/plain")
    got = requests.get(get)
    assert got.content == b"a,b" and got.headers["content-type"] == "text/plain"
    assert got.headers["content-disposition"] == "attachment; filename=r.csv"
    assert requests.delete(signed(mcle, "xml-signed", "report.csv", "DELETE")).status_code == 204

    old = signed(mcle, "xml-signed", "report.csv", "GET")
    date = old.split("X-Goog-Date=")[1].split("&")[0]
    expired = requests.get(old.replace(date, "20000101T000000Z"))
    assert expired.status_code == 400 and "<Code>ExpiredToken</Code>" in expired.text


def test_node_client_paths(mcle):
    client(mcle).create_bucket("xml-node")
    listed = requests.get(f"{mcle}/b/xml-node/o", headers={"x-goog-api-client": "gl-node/22"})
    assert listed.status_code == 200 and listed.json()["kind"] == "storage#objects"


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_uploads_are_judged_on_the_object_name(enforced):
    gcs = client(enforced)
    bucket = gcs.create_bucket("xml-iam")
    allowed = {"title": "incoming",
               "expression": 'resource.name.startsWith("projects/_/buckets/xml-iam/objects/in/")'}
    requests.put(f"{enforced}/storage/v1/b/xml-iam/iam", json={"version": 3, "bindings": [
        {"role": "roles/storage.objectCreator", "condition": allowed,
         "members": ["allUsers", f"serviceAccount:{SIGNER}"]},
    ]}).raise_for_status()

    bucket.blob("in/multipart").upload_from_string(b"a")
    big = bucket.blob("in/resumable", chunk_size=256 * 1024)
    big.upload_from_string(b"r" * (600 * 1024))
    media = f"{enforced}/upload/storage/v1/b/xml-iam/o?uploadType=media&name="
    assert requests.post(media + "in/media", data=b"m").status_code == 200

    for upload in (
        lambda: bucket.blob("out/multipart").upload_from_string(b"a"),
        lambda: bucket.blob("out/resumable", chunk_size=256 * 1024).upload_from_string(b"r" * (600 * 1024)),
    ):
        with pytest.raises(ex.Forbidden):
            upload()
    assert requests.post(media + "out/media", data=b"m").status_code == 403
    # An allowed name in the query does not carry a refused one in the body.
    both = requests.post(
        f"{enforced}/upload/storage/v1/b/xml-iam/o?uploadType=multipart&name=in/decoy",
        headers={"content-type": "multipart/related; boundary=b"},
        data=b'--b\r\ncontent-type: application/json\r\n\r\n{"name": "out/body"}\r\n'
             b"--b\r\ncontent-type: text/plain\r\n\r\nx\r\n--b--")
    assert both.status_code == 403

    assert requests.put(signed(enforced, "xml-iam", "in/signed", "PUT"), data=b"s").status_code == 200
    refused = requests.put(signed(enforced, "xml-iam", "out/signed", "PUT"), data=b"s")
    assert refused.status_code == 403 and "<Code>AccessDenied</Code>" in refused.text
    read = requests.get(signed(enforced, "xml-iam", "in/signed", "GET"))
    assert read.status_code == 403
