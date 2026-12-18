# verifies(L2): azure/storage: StorageAccounts_Create, StorageAccounts_GetProperties, StorageAccounts_Update, StorageAccounts_Delete
# verifies(L2): azure/storage: StorageAccounts_List, StorageAccounts_ListByResourceGroup, StorageAccounts_CheckNameAvailability
# verifies(L2): azure/storage: StorageAccounts_ListKeys, StorageAccounts_RegenerateKey
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.storage import StorageManagementClient
from azure.mgmt.storage.models import StorageAccountRegenerateKeyParameters

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def storage(mcle):
    return StorageManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def key_list(result):
    return [{"name": k.get("key_name") or k.get("keyName"), "value": k["value"], "permissions": k["permissions"]}
            for k in result.as_dict()["keys"]]


def name():
    return f"st{uuid.uuid4().hex[:12]}"


def test_account_lifecycle(storage):
    rg, acct = f"rg{uuid.uuid4().hex[:8]}", name()
    poller = storage.storage_accounts.begin_create(
        rg, acct, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_RAGRS"}})
    created = poller.result()
    assert created.name == acct and created.kind == "StorageV2" and created.sku.name == "Standard_RAGRS"
    assert created.provisioning_state == "Succeeded"
    assert created.primary_endpoints.blob == f"https://{acct}.blob.core.windows.net/"
    assert created.secondary_location == "westus"
    assert created.minimum_tls_version == "TLS1_2" and created.enable_https_traffic_only is True

    got = storage.storage_accounts.get_properties(rg, acct)
    assert got.id == created.id and got.sku.tier == "Standard"

    updated = storage.storage_accounts.update(rg, acct, {"sku": {"name": "Standard_LRS"}, "tags": {"env": "dev"}})
    assert updated.tags == {"env": "dev"} and updated.sku.name == "Standard_LRS"
    assert updated.secondary_location is None

    other = name()
    storage.storage_accounts.begin_create(rg, other, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    assert {a.name for a in storage.storage_accounts.list_by_resource_group(rg)} == {acct, other}
    assert {acct, other} <= {a.name for a in storage.storage_accounts.list()}
    assert list(storage.storage_accounts.list_by_resource_group(f"rg{uuid.uuid4().hex[:8]}")) == []

    storage.storage_accounts.delete(rg, other)
    with pytest.raises(ResourceNotFoundError):
        storage.storage_accounts.get_properties(rg, other)
    storage.storage_accounts.delete(rg, other)
    assert {a.name for a in storage.storage_accounts.list_by_resource_group(rg)} == {acct}


def test_name_availability(storage):
    acct = name()
    assert storage.storage_accounts.check_name_availability({"name": acct, "type": "Microsoft.Storage/storageAccounts"}).name_available is True
    storage.storage_accounts.begin_create(
        f"rg{uuid.uuid4().hex[:8]}", acct, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    taken = storage.storage_accounts.check_name_availability({"name": acct, "type": "Microsoft.Storage/storageAccounts"})
    assert taken.name_available is False and taken.reason == "AlreadyExists" and taken.message
    for bad in ("ab", "UPPERCASE1", "has-dash1", "a" * 25):
        res = storage.storage_accounts.check_name_availability({"name": bad, "type": "Microsoft.Storage/storageAccounts"})
        assert res.name_available is False and res.reason == "AccountNameInvalid", bad


def test_create_rejects_invalid_names(storage):
    rg = f"rg{uuid.uuid4().hex[:8]}"
    for bad in ("ab", "UPPERCASE1", "has-dash1", "a" * 25):
        with pytest.raises(HttpResponseError):
            storage.storage_accounts.begin_create(rg, bad, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()


def test_keys(storage):
    rg, acct = f"rg{uuid.uuid4().hex[:8]}", name()
    storage.storage_accounts.begin_create(rg, acct, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    keys = key_list(storage.storage_accounts.list_keys(rg, acct))
    assert [k["name"] for k in keys] == ["key1", "key2"]
    assert all(k["value"] and k["permissions"] == "FULL" for k in keys)
    assert keys[0]["value"] != keys[1]["value"]

    regen = key_list(storage.storage_accounts.regenerate_key(rg, acct, StorageAccountRegenerateKeyParameters(key_name="key1")))
    assert regen[0]["value"] != keys[0]["value"] and regen[1]["value"] == keys[1]["value"]
    assert key_list(storage.storage_accounts.list_keys(rg, acct))[0]["value"] == regen[0]["value"]

    with pytest.raises(HttpResponseError):
        storage.storage_accounts.regenerate_key(rg, acct, StorageAccountRegenerateKeyParameters(key_name="key3"))
    missing = name()
    with pytest.raises(ResourceNotFoundError):
        storage.storage_accounts.list_keys(rg, missing)
    with pytest.raises(ResourceNotFoundError):
        storage.storage_accounts.regenerate_key(rg, missing, StorageAccountRegenerateKeyParameters(key_name="key1"))
