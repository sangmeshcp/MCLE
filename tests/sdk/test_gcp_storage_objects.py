# verifies(L2): gcp/storage: objects.insert, objects.insert.media, objects.insert.resumable, objects.get, objects.download
# verifies(L2): gcp/storage: objects.patch, objects.update, objects.delete, objects.list, objects.copy, objects.rewrite, objects.compose
import base64
import hashlib

import pytest
from google.api_core import exceptions as ex
from google.auth.credentials import AnonymousCredentials
from google.cloud import storage


@pytest.fixture
def client(mcle):
    return storage.Client(project="p1", credentials=AnonymousCredentials(),
                          client_options={"api_endpoint": mcle})


def test_objects_preconditions_ranges_and_metadata(client):
    bucket = client.create_bucket("gcs-data")
    blob = bucket.blob("dir/a.txt")
    blob.upload_from_string(b"0123456789", content_type="text/plain")
    blob.reload()
    assert blob.size == 10 and blob.content_type == "text/plain"
    assert blob.md5_hash == base64.b64encode(hashlib.md5(b"0123456789").digest()).decode()
    gen = blob.generation

    assert blob.download_as_bytes() == b"0123456789"
    assert blob.download_as_bytes(start=2, end=4) == b"234"
    assert bucket.blob("dir/a.txt").download_as_bytes(if_generation_match=gen) == b"0123456789"
    with pytest.raises(ex.PreconditionFailed):
        bucket.blob("dir/a.txt").download_as_bytes(if_generation_match=gen + 1)
    with pytest.raises(ex.NotFound):
        bucket.blob("missing").download_as_bytes()

    # Create-only and compare-and-swap writes.
    with pytest.raises(ex.PreconditionFailed):
        bucket.blob("dir/a.txt").upload_from_string(b"x", if_generation_match=0)
    bucket.blob("dir/b.txt").upload_from_string(b"b", if_generation_match=0)
    with pytest.raises(ex.PreconditionFailed):
        bucket.blob("dir/a.txt").upload_from_string(b"x", if_generation_match=gen + 1)
    bucket.blob("dir/a.txt").upload_from_string(b"new", if_generation_match=gen)
    fresh = bucket.get_blob("dir/a.txt")
    assert fresh.generation > gen and fresh.metageneration == 1

    fresh.metadata = {"owner": "me"}
    fresh.patch()
    assert fresh.metageneration == 2 and fresh.metadata == {"owner": "me"}
    fresh.content_type = "application/json"
    fresh.update()
    assert bucket.get_blob("dir/a.txt").content_type == "application/json"
    with pytest.raises(ex.PreconditionFailed):
        fresh.patch(if_metageneration_match=1)

    copied = bucket.copy_blob(fresh, bucket, "copy.txt")
    assert copied.download_as_bytes() == b"new" and copied.metadata == {"owner": "me"}
    rewritten = bucket.blob("rewritten.txt")
    rewritten.rewrite(fresh)
    assert rewritten.download_as_bytes() == b"new"

    composed = bucket.blob("composed.txt")
    composed.compose([bucket.blob("dir/a.txt"), bucket.blob("dir/b.txt")])
    composed.reload()
    assert composed.download_as_bytes() == b"newb" and composed.component_count == 2

    names = [b.name for b in client.list_blobs("gcs-data")]
    assert names == ["composed.txt", "copy.txt", "dir/a.txt", "dir/b.txt", "rewritten.txt"]
    top = client.list_blobs("gcs-data", delimiter="/")
    assert [b.name for b in top] == ["composed.txt", "copy.txt", "rewritten.txt"]
    assert top.prefixes == {"dir/"}
    assert [b.name for b in client.list_blobs("gcs-data", max_results=10, page_size=2)] == names
    assert [b.name for b in client.list_blobs("gcs-data", start_offset="d", end_offset="e")] == ["dir/a.txt", "dir/b.txt"]

    with pytest.raises(ex.Conflict):
        bucket.delete()
    bucket.delete(force=True)


def test_generations(client):
    bucket = client.bucket("gcs-ver")
    bucket.versioning_enabled = True
    client.create_bucket(bucket)
    blob = bucket.blob("k")
    blob.upload_from_string(b"one")
    g1 = bucket.get_blob("k").generation
    blob.upload_from_string(b"two")
    g2 = bucket.get_blob("k").generation
    assert g2 > g1
    assert bucket.blob("k", generation=g1).download_as_bytes() == b"one"

    bucket.blob("k").delete()
    assert bucket.get_blob("k") is None
    versions = list(client.list_blobs("gcs-ver", versions=True))
    assert [(v.name, v.generation) for v in versions] == [("k", g2), ("k", g1)]
    assert all(v.time_deleted is not None for v in versions)
    assert list(client.list_blobs("gcs-ver")) == []

    bucket.copy_blob(bucket.blob("k", generation=g1), bucket, "k", source_generation=g1)
    assert bucket.blob("k").download_as_bytes() == b"one"
    bucket.blob("k", generation=g1).delete()
    assert [v.generation for v in client.list_blobs("gcs-ver", versions=True)].count(g1) == 0


def test_resumable_upload(client):
    bucket = client.create_bucket("gcs-big")
    data = bytes(range(256)) * 4096 + b"tail"
    blob = bucket.blob("big.bin", chunk_size=256 * 1024)
    blob.upload_from_string(data, content_type="application/octet-stream")
    got = bucket.get_blob("big.bin")
    assert got.size == len(data)
    assert got.md5_hash == base64.b64encode(hashlib.md5(data).digest()).decode()
    assert bucket.blob("big.bin").download_as_bytes() == data
    with pytest.raises(ex.PreconditionFailed):
        bucket.blob("big.bin", chunk_size=256 * 1024).upload_from_string(data, if_generation_match=0)
