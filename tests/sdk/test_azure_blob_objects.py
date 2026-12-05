# verifies(L2): azure/blob: BlockBlob_Upload, Blob_Download, Blob_GetProperties, Blob_Delete, Blob_SetMetadata, Blob_SetHTTPHeaders, Blob_SetTier
# verifies(L2): azure/blob: BlockBlob_StageBlock, BlockBlob_CommitBlockList, BlockBlob_GetBlockList, BlockBlob_PutBlobFromUrl, Blob_StartCopyFromURL, Blob_CopyFromURL
# verifies(L2): azure/blob: Container_ListBlobFlatSegment, Container_ListBlobHierarchySegment
import base64
import json
import urllib.request

import pytest
from azure.core import MatchConditions
from azure.core.exceptions import HttpResponseError, ResourceModifiedError, ResourceNotFoundError
from azure.storage.blob import BlobBlock, BlobServiceClient, ContentSettings

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-blob{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()


def _container(mcle, account, container, versioning=False, **kw):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    acct = f"/providers/Microsoft.Storage/storageAccounts/{account}"
    _arm(mcle, f"{acct}?api-version=2023-05-01",
         {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}})
    if versioning:
        _arm(mcle, f"{acct}/blobServices/default?api-version=2023-05-01",
             {"properties": {"isVersioningEnabled": True}})
    _arm(mcle, f"{acct}/blobServices/default/containers/{container}?api-version=2023-05-01", {"properties": {}})
    svc = BlobServiceClient(f"http://{account}.blob.core.windows.net",
                            credential={"account_name": account, "account_key": KEY},
                            proxies={"http": mcle}, **kw)
    return svc.get_container_client(container)


def test_upload_download_ranges_and_conditions(mcle):
    c = _container(mcle, "blobacct1", "data")
    b = c.get_blob_client("dir/a.txt")
    up = b.upload_blob(b"hello world", metadata={"owner": "me"},
                       content_settings=ContentSettings(content_type="text/plain"))
    assert b.download_blob().readall() == b"hello world"
    assert b.download_blob(offset=6, length=5).readall() == b"world"
    p = b.get_blob_properties()
    assert p.size == 11 and p.metadata == {"owner": "me"}
    assert p.content_settings.content_type == "text/plain"
    assert p.etag == up["etag"]

    with pytest.raises(ResourceModifiedError):
        b.upload_blob(b"x", overwrite=True, etag='"0xBAD"', match_condition=MatchConditions.IfNotModified)
    with pytest.raises(Exception):
        b.upload_blob(b"again")  # exists and overwrite is off

    b.set_blob_metadata({"team": "x"})
    b.set_http_headers(ContentSettings(content_type="application/json"))
    b.set_standard_blob_tier("Cool")
    p = b.get_blob_properties()
    assert p.metadata == {"team": "x"} and p.content_settings.content_type == "application/json"
    assert p.blob_tier == "Cool"

    c.get_blob_client("empty").upload_blob(b"")
    assert c.get_blob_client("empty").download_blob().readall() == b""

    b.delete_blob()
    with pytest.raises(ResourceNotFoundError):
        b.download_blob().readall()


def test_blocks_listing_and_copy(mcle):
    c = _container(mcle, "blobacct2", "data", max_single_put_size=1024, max_block_size=1024)
    b = c.get_blob_client("big.bin")
    ids = [base64.b64encode(f"block-{i:03}".encode()).decode() for i in range(3)]
    for i, bid in enumerate(ids):
        b.stage_block(bid, bytes([65 + i]) * 4)
    committed, uncommitted = b.get_block_list("all")
    assert committed == [] and sorted(x.id for x in uncommitted) == sorted(ids)
    b.commit_block_list([BlobBlock(block_id=ids[2]), BlobBlock(block_id=ids[0])])
    assert b.download_blob().readall() == b"CCCCAAAA"
    committed, uncommitted = b.get_block_list("all")
    assert [x.id for x in committed] == [ids[2], ids[0]] and uncommitted == []

    # A large upload goes through blocks.
    big = bytes(range(256)) * 40
    c.get_blob_client("chunked.bin").upload_blob(big)
    assert c.get_blob_client("chunked.bin").download_blob().readall() == big

    for n in ["a/1", "a/2", "b/1", "c"]:
        c.get_blob_client(n).upload_blob(n.encode())
    names = [x.name for x in c.list_blobs(name_starts_with="a/")]
    assert names == ["a/1", "a/2"]
    walk = [x.name for x in c.walk_blobs(delimiter="/")]
    assert walk == ["a/", "b/", "big.bin", "c", "chunked.bin"]
    pages = c.list_blobs(results_per_page=2).by_page()
    assert [len(list(p)) for p in pages] == [2, 2, 2]

    src = c.get_blob_client("c").url
    dst = c.get_blob_client("copy-of-c")
    props = dst.start_copy_from_url(src)
    assert props["copy_status"] == "success"
    assert dst.download_blob().readall() == b"c"
    sync = c.get_blob_client("sync-of-c")
    sync.start_copy_from_url(src, requires_sync=True)
    assert sync.download_blob().readall() == b"c"
    put = c.get_blob_client("put-of-c")
    put.upload_blob_from_url(src)
    assert put.download_blob().readall() == b"c"
    with pytest.raises(HttpResponseError):
        c.get_blob_client("nope").start_copy_from_url(c.get_blob_client("missing").url, requires_sync=True)


def test_versions(mcle):
    c = _container(mcle, "blobacct3", "data", versioning=True)
    b = c.get_blob_client("v.txt")
    v1 = b.upload_blob(b"one")["version_id"]
    v2 = b.upload_blob(b"two", overwrite=True)["version_id"]
    assert v1 and v2 and v1 != v2
    assert b.download_blob().readall() == b"two"
    assert b.download_blob(version_id=v1).readall() == b"one"
    listed = [(x.name, x.version_id, bool(x.is_current_version)) for x in c.list_blobs(include=["versions"])]
    assert listed == [("v.txt", v2, True), ("v.txt", v1, False)]
    b.delete_blob()
    with pytest.raises(ResourceNotFoundError):
        b.download_blob().readall()
    assert b.download_blob(version_id=v2).readall() == b"two"
    c.get_blob_client("v.txt", version_id=v1).delete_blob()
    with pytest.raises(ResourceNotFoundError):
        b.download_blob(version_id=v1).readall()
