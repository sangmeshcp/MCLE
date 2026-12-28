# verifies(L2): azure/loganalytics: LinkedServices_CreateOrUpdate, LinkedServices_Get, LinkedServices_Delete, LinkedServices_ListByWorkspace, DataExports_CreateOrUpdate, DataExports_Get, DataExports_Delete, DataExports_ListByWorkspace, DataSources_CreateOrUpdate, DataSources_Get, DataSources_Delete, DataSources_ListByWorkspace, LinkedStorageAccounts_CreateOrUpdate, LinkedStorageAccounts_Get, LinkedStorageAccounts_Delete, LinkedStorageAccounts_ListByWorkspace, Tables_CreateOrUpdate, Tables_Get, Tables_Delete, Tables_ListByWorkspace, Tables_Update
# verifies(L2): azure/storage: FileShares_Create, FileShares_Get, FileShares_Update, FileShares_Delete, FileShares_List, EncryptionScopes_Put, EncryptionScopes_Get, EncryptionScopes_Patch, EncryptionScopes_List
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.loganalytics import LogAnalyticsManagementClient
from azure.mgmt.storage import StorageManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def client(kind, mcle):
    return kind(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())


def done(result):
    return result.result() if hasattr(result, "result") else result


def test_log_analytics_workspace_children(mcle):
    logs = client(LogAnalyticsManagementClient, mcle)
    rg, ws = f"rg{uuid.uuid4().hex[:8]}", f"log{uuid.uuid4().hex[:10]}"
    logs.workspaces.begin_create_or_update(rg, ws, {"location": "eastus"}).result()
    cases = [
        ("linked_services", "automation", {"properties": {"resourceId": "/x"}}),
        ("data_exports", "out", {"properties": {"tableNames": ["Heartbeat"]}}),
        ("data_sources", "events", {"kind": "WindowsEvent", "properties": {"eventLogName": "System"}}),
        ("linked_storage_accounts", "CustomLogs", {"properties": {"storageAccountIds": ["/x"]}}),
        ("tables", "App_CL", {"properties": {"plan": "Analytics"}}),
    ]
    # The oldest SDK can only read and update tables.
    if not hasattr(logs.tables, "begin_create_or_update"):
        cases = cases[:-1]
    for group, name, body in cases:
        ops = getattr(logs, group)
        create = getattr(ops, "begin_create_or_update", None) or ops.create_or_update
        assert done(create(rg, ws, name, body)).name == name
        assert ops.get(rg, ws, name).name == name
        listed = ops.list_by_workspace(rg, ws, filter="kind='WindowsEvent'") if group == "data_sources" \
            else ops.list_by_workspace(rg, ws)
        assert [x.name for x in listed] == [name], group
    if cases[-1][0] == "tables":
        done(getattr(logs.tables, "begin_update")(rg, ws, "App_CL", {"properties": {"retentionInDays": 60}}))
        assert logs.tables.get(rg, ws, "App_CL").retention_in_days == 60
    for group, name, _ in cases:
        ops = getattr(logs, group)
        delete = getattr(ops, "begin_delete", None) or ops.delete
        done(delete(rg, ws, name))
        with pytest.raises(ResourceNotFoundError):
            ops.get(rg, ws, name)


def test_file_shares_and_encryption_scopes(mcle):
    storage = client(StorageManagementClient, mcle)
    rg, account = f"rg{uuid.uuid4().hex[:8]}", f"st{uuid.uuid4().hex[:12]}"
    storage.storage_accounts.begin_create(
        rg, account, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    shares = storage.file_shares
    made = shares.create(rg, account, "data", {"properties": {"shareQuota": 10}})
    assert made.share_quota == 10 and made.enabled_protocols == "SMB"
    shares.update(rg, account, "data", {"properties": {"shareQuota": 20}})
    assert shares.get(rg, account, "data").share_quota == 20
    assert [s.name for s in shares.list(rg, account)] == ["data"]
    with pytest.raises(HttpResponseError):
        shares.create(rg, account, "Not_Valid", {})
    shares.delete(rg, account, "data")
    with pytest.raises(ResourceNotFoundError):
        shares.get(rg, account, "data")

    scopes = storage.encryption_scopes
    scopes.put(rg, account, "scope1", {})
    scopes.patch(rg, account, "scope1", {"properties": {"state": "Disabled"}})
    assert scopes.get(rg, account, "scope1").state == "Disabled"
    assert [s.name for s in scopes.list(rg, account)] == ["scope1"]
