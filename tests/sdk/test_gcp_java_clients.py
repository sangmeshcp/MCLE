"""What Google's Java clients do that the others do not: compress requests, and send PATCH as POST."""
import gzip
import json
import uuid

import requests


def post(mcle, path, body, encoding="gzip"):
    return requests.post(mcle + path, data=body, headers={
        "Authorization": "Bearer t", "Content-Type": "application/json", "Content-Encoding": encoding})


def test_json_bodies_may_be_compressed(mcle):
    name = f"gz-{uuid.uuid4().hex[:8]}"
    body = gzip.compress(json.dumps({"name": name}).encode())
    r = post(mcle, "/storage/v1/b?project=p", body)
    assert (r.status_code, r.json()["name"]) == (200, name)
    # A body that is not what the header says, and one that expands past the limit.
    assert post(mcle, "/storage/v1/b?project=p", b"{}").status_code == 400
    assert post(mcle, "/storage/v1/b?project=p", gzip.compress(b" " * (65 << 20))).status_code == 400


def test_uploads_may_be_compressed(mcle):
    """A multipart upload and the start of a resumable one are compressed as a whole."""
    bucket = f"gz-{uuid.uuid4().hex[:8]}"
    assert post(mcle, "/storage/v1/b?project=p", gzip.compress(json.dumps({"name": bucket}).encode())).ok
    upload = f"/upload/storage/v1/b/{bucket}/o"
    data = b"line\r\n" * 100
    parts = b"".join([
        b'--B\r\ncontent-type: application/json\r\n\r\n{"name": "whole", "contentType": "text/plain"}\r\n',
        b"--B\r\ncontent-type: text/plain\r\n\r\n", data, b"\r\n--B--"])
    r = requests.post(f"{mcle}{upload}?uploadType=multipart", data=gzip.compress(parts), headers={
        "Authorization": "Bearer t", "Content-Type": "multipart/related; boundary=B", "Content-Encoding": "gzip"})
    assert r.status_code == 200, r.text
    assert (r.json()["name"], r.json()["size"], r.json().get("contentEncoding")) == ("whole", str(len(data)), None)
    r = post(mcle, f"{upload}?uploadType=resumable", gzip.compress(b'{"name": "later"}'))
    assert r.status_code == 200, r.text
    # The data of an upload is stored as sent.
    packed = gzip.compress(data)
    assert requests.put(r.headers["Location"], data=packed, headers={"Authorization": "Bearer t"}).ok
    for name, stored in [("whole", data), ("later", packed)]:
        got = requests.get(f"{mcle}/storage/v1/b/{bucket}/o/{name}?alt=media", headers={"Authorization": "Bearer t"})
        assert got.content == stored
    assert requests.post(f"{mcle}{upload}?uploadType=multipart", data=b"not gzip", headers={
        "Authorization": "Bearer t", "Content-Type": "multipart/related; boundary=B",
        "Content-Encoding": "gzip"}).status_code == 400


def test_a_post_may_name_another_method(mcle):
    bucket = f"mo-{uuid.uuid4().hex[:8]}"
    auth = {"Authorization": "Bearer t"}
    assert requests.post(f"{mcle}/storage/v1/b?project=p", json={"name": bucket}, headers=auth).ok
    url = f"{mcle}/storage/v1/b/{bucket}"
    r = requests.post(url, json={"labels": {"k": "v"}}, headers={**auth, "X-HTTP-Method-Override": "PATCH"})
    assert (r.status_code, r.json()["labels"]) == (200, {"k": "v"})
    assert requests.post(url, headers={**auth, "X-HTTP-Method-Override": "TRACE"}).status_code >= 400
    assert requests.post(url, headers={**auth, "X-HTTP-Method-Override": "DELETE"}).ok
    assert requests.get(url, headers=auth).status_code == 404
