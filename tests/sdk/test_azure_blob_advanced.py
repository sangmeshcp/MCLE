# verifies(L2): azure/blob: Service_ListContainersSegment, Service_GetAccountInfo, Service_GetStatistics, Service_GetUserDelegationKey, Service_FilterBlobs, Service_SubmitBatch
# verifies(L2): azure/blob: Container_GetAccessPolicy, Container_SetAccessPolicy, Container_Restore, Container_Rename, Container_SubmitBatch, Container_FilterBlobs, Container_GetAccountInfo
# verifies(L2): azure/blob: Container_AcquireLease, Container_ReleaseLease, Container_RenewLease, Container_ChangeLease, Container_BreakLease
# verifies(L2): azure/blob: Blob_AcquireLease, Blob_ReleaseLease, Blob_RenewLease, Blob_ChangeLease, Blob_BreakLease, Blob_CreateSnapshot, Blob_Undelete, Blob_AbortCopyFromURL
# verifies(L2): azure/blob: Blob_GetTags, Blob_SetTags, Blob_GetAccountInfo, Blob_SetLegalHold, Blob_SetImmutabilityPolicy, Blob_DeleteImmutabilityPolicy, BlockBlob_StageBlockFromURL
# verifies(L2): azure/blob: AppendBlob_Create, AppendBlob_AppendBlock, AppendBlob_AppendBlockFromUrl, AppendBlob_Seal
# verifies(L2): azure/blob: PageBlob_Create, PageBlob_UploadPages, PageBlob_UploadPagesFromURL, PageBlob_ClearPages, PageBlob_Resize, PageBlob_UpdateSequenceNumber
# verifies(L2): azure/blob: PageBlob_GetPageRanges, PageBlob_GetPageRangesDiff, PageBlob_CopyIncremental
import base64
import json
import urllib.request
from datetime import datetime, timedelta, timezone

import pytest
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.identity import ClientSecretCredential
from azure.storage.blob import (
    AccessPolicy, BlobLeaseClient, BlobServiceClient, ImmutabilityPolicy, SequenceNumberAction,
)

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-blobx{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()


def _service(mcle, account, sku="Standard_LRS", props=None, **kw):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    acct = f"/providers/Microsoft.Storage/storageAccounts/{account}"
    _arm(mcle, f"{acct}?api-version=2023-05-01",
         {"location": "eastus", "kind": "StorageV2", "sku": {"name": sku}})
    if props:
        _arm(mcle, f"{acct}/blobServices/default?api-version=2023-05-01", {"properties": props})
    return BlobServiceClient(f"http://{account}.blob.core.windows.net",
                             credential={"account_name": account, "account_key": KEY},
                             proxies={"http": mcle}, **kw)


def _code(err):
    return err.value.error_code


def test_containers_listing_acl_leases_and_account(mcle):
    svc = _service(mcle, "blobadv1", sku="Standard_RAGRS")
    for name in ("alpha", "beta", "gamma"):
        svc.create_container(name, metadata={"team": name})
    listed = list(svc.list_containers(include_metadata=True))
    assert [c.name for c in listed] == ["alpha", "beta", "gamma"]
    assert listed[0].metadata == {"team": "alpha"}
    assert [c.name for c in svc.list_containers(name_starts_with="b")] == ["beta"]
    pages = svc.list_containers(results_per_page=2).by_page()
    assert [c.name for c in next(pages)] == ["alpha", "beta"]
    assert svc.get_account_information()["sku_name"] == "Standard_RAGRS"
    assert svc.get_service_stats()["geo_replication"]["status"] == "live"

    c = svc.get_container_client("alpha")
    assert c.get_account_information()["account_kind"] == "StorageV2"
    start = datetime(2026, 1, 1, tzinfo=timezone.utc)
    c.set_container_access_policy({"reader": AccessPolicy(permission="r", start=start)})
    policy = c.get_container_access_policy()
    assert policy["signed_identifiers"][0].id == "reader"
    assert policy["signed_identifiers"][0].access_policy.permission == "r"

    lease = c.acquire_lease(lease_duration=15)
    assert c.get_container_properties().lease.state == "leased"
    with pytest.raises(HttpResponseError) as e:
        c.delete_container()
    assert _code(e) == "LeaseIdMissing"
    with pytest.raises(ResourceExistsError):
        c.acquire_lease()
    lease.renew()
    new = "11111111-2222-3333-4444-555555555555"
    lease.change(new)
    assert lease.id == new
    lease.release()
    second = c.acquire_lease()
    second.break_lease(lease_break_period=0)
    assert c.get_container_properties().lease.state == "broken"
    c.delete_container()


def test_blob_leases_snapshots_and_tags(mcle):
    svc = _service(mcle, "blobadv2")
    c = svc.create_container("data")
    b = c.get_blob_client("a.txt")
    b.upload_blob(b"one", tags={"project": "x", "n": "1"})
    assert b.get_blob_properties().tag_count == 2
    assert b.get_blob_tags() == {"project": "x", "n": "1"}

    lease = b.acquire_lease()
    with pytest.raises(HttpResponseError) as e:
        b.upload_blob(b"two", overwrite=True)
    assert _code(e) == "LeaseIdMissing"
    b.upload_blob(b"two", overwrite=True, lease=lease, tags={"project": "x", "n": "2"})
    assert b.get_blob_properties().lease.state == "leased"
    lease.renew()
    lease.change("aaaaaaaa-2222-3333-4444-555555555555")
    lease.break_lease(lease_break_period=0)
    lease2 = BlobLeaseClient(b)
    lease2.acquire(lease_duration=15)
    lease2.release()

    snap = b.create_snapshot()
    b.upload_blob(b"three", overwrite=True)
    old = c.get_blob_client("a.txt", snapshot=snap["snapshot"])
    assert old.download_blob().readall() == b"two"
    listed = list(c.list_blobs(include=["snapshots", "tags"]))
    assert [(x.name, x.snapshot) for x in listed] == [("a.txt", snap["snapshot"]), ("a.txt", None)]
    assert listed[0].tags == {"project": "x", "n": "2"}
    with pytest.raises(HttpResponseError) as e:
        b.delete_blob()
    assert _code(e) == "SnapshotsPresent"
    b.delete_blob(delete_snapshots="include")
    assert list(c.list_blobs(include=["snapshots"])) == []

    b.upload_blob(b"tagged")
    b.set_blob_tags({"project": "y", "n": "5"})
    found = list(svc.find_blobs_by_tags("\"project\"='y' AND \"n\">'4'"))
    assert [(f.name, f.container_name) for f in found] == [("a.txt", "data")]
    assert [f.name for f in c.find_blobs_by_tags("\"project\"='y'")] == ["a.txt"]
    assert list(c.find_blobs_by_tags("\"project\"='z'")) == []
    assert b.get_account_information()["sku_name"] == "Standard_LRS"
    with pytest.raises(HttpResponseError) as e:
        b.abort_copy("11111111-2222-3333-4444-555555555555")
    assert _code(e) == "NoPendingCopyOperation"

    b.set_legal_hold(True)
    with pytest.raises(HttpResponseError) as e:
        b.delete_blob()
    assert _code(e) == "BlobImmutableDueToPolicy"
    b.set_legal_hold(False)
    until = datetime.now(timezone.utc) + timedelta(days=30)
    b.set_immutability_policy(ImmutabilityPolicy(expiry_time=until, policy_mode="Unlocked"))
    with pytest.raises(HttpResponseError):
        b.upload_blob(b"no", overwrite=True)
    b.delete_immutability_policy()
    b.delete_blob()


def test_append_and_page_blobs(mcle):
    svc = _service(mcle, "blobadv3")
    c = svc.create_container("data")
    src = c.get_blob_client("source")
    src.upload_blob(b"S" * 1024)

    log = c.get_blob_client("log")
    log.create_append_blob()
    assert log.append_block(b"ab")["blob_append_offset"] == "0"
    log.append_block_from_url(src.url, source_offset=0, source_length=2)
    assert log.download_blob().readall() == b"abSS"
    with pytest.raises(HttpResponseError) as e:
        log.append_block(b"x", appendpos_condition=1)
    assert _code(e) == "AppendPositionConditionNotMet"
    log.seal_append_blob()
    assert log.get_blob_properties().is_append_blob_sealed
    with pytest.raises(HttpResponseError) as e:
        log.append_block(b"x")
    assert _code(e) == "BlobIsSealed"

    disk = c.get_blob_client("disk")
    disk.create_page_blob(2048, sequence_number=3)
    disk.upload_page(b"A" * 512, offset=0, length=512)
    disk.upload_pages_from_url(src.url, offset=1024, length=512, source_offset=0)
    ranges, _ = disk.get_page_ranges()
    assert [(r["start"], r["end"]) for r in ranges] == [(0, 511), (1024, 1535)]
    first = disk.create_snapshot()["snapshot"]
    disk.clear_page(offset=0, length=512)
    disk.upload_page(b"B" * 512, offset=512, length=512)
    changed, cleared = disk.get_page_ranges(previous_snapshot_diff=first)
    assert [(r["start"], r["end"]) for r in changed] == [(512, 1023)]
    assert [(r["start"], r["end"]) for r in cleared] == [(0, 511)]
    disk.set_sequence_number(SequenceNumberAction.Increment)
    assert disk.get_blob_properties().page_blob_sequence_number == 4
    disk.resize_blob(1024)
    assert disk.download_blob().readall() == bytes(512) + b"B" * 512
    copy = c.get_blob_client("disk-copy")
    copy.start_copy_from_url(f"{disk.url}?snapshot={first}", incremental_copy=True)
    assert copy.download_blob().readall()[:512] == b"A" * 512

    block = c.get_blob_client("assembled")
    bid = base64.b64encode(b"0001").decode()
    block.stage_block_from_url(bid, src.url, source_offset=0, source_length=4)
    block.commit_block_list([bid])
    assert block.download_blob().readall() == b"SSSS"


def test_soft_delete_restore_rename_and_batch(mcle):
    svc = _service(mcle, "blobadv4", props={
        "deleteRetentionPolicy": {"enabled": True, "days": 3},
        "containerDeleteRetentionPolicy": {"enabled": True, "days": 3}})
    c = svc.create_container("data")
    b = c.get_blob_client("a.txt")
    b.upload_blob(b"keep me")
    b.delete_blob()
    with pytest.raises(ResourceNotFoundError):
        b.get_blob_properties()
    deleted = [x for x in c.list_blobs(include=["deleted"]) if x.deleted]
    assert [x.name for x in deleted] == ["a.txt"] and deleted[0].remaining_retention_days == 3
    b.undelete_blob()
    assert b.download_blob().readall() == b"keep me"

    svc.delete_container("data")
    gone = [x for x in svc.list_containers(include_deleted=True) if x.deleted]
    assert [x.name for x in gone] == ["data"]
    svc.undelete_container("data", gone[0].version)
    assert b.download_blob().readall() == b"keep me"
    renamed = svc._rename_container("data", "data2")
    assert renamed.get_blob_client("a.txt").download_blob().readall() == b"keep me"

    c2 = svc.get_container_client("data2")
    for i in range(3):
        c2.upload_blob(f"f{i}", b"x")
    c2.set_standard_blob_tier_blobs("Cool", "f0", "f1")
    assert c2.get_blob_client("f0").get_blob_properties().blob_tier == "Cool"
    results = list(c2.delete_blobs("f0", "f1", "missing", raise_on_any_failure=False))
    assert [r.status_code for r in results] == [202, 202, 404]
    assert sorted(x.name for x in c2.list_blobs()) == ["a.txt", "f2"]


def test_user_delegation_key_needs_a_token(mcle):
    svc = _service(mcle, "blobadv5")
    start = datetime.now(timezone.utc)
    with pytest.raises(HttpResponseError) as e:
        svc.get_user_delegation_key(start, start + timedelta(hours=1))
    assert _code(e) == "AuthenticationFailed"
