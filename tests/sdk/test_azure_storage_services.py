# verifies(L2): azure/storage: BlobServices_GetServiceProperties, BlobServices_SetServiceProperties, BlobServices_List
# verifies(L2): azure/storage: FileServices_GetServiceProperties, FileServices_SetServiceProperties, FileServices_List
# verifies(L2): azure/storage: QueueServices_GetServiceProperties, QueueServices_SetServiceProperties, QueueServices_List
# verifies(L2): azure/storage: TableServices_GetServiceProperties, TableServices_SetServiceProperties, TableServices_List
# verifies(L2): azure/storage: BlobContainers_Create, BlobContainers_Get, BlobContainers_Update, BlobContainers_Delete, BlobContainers_List
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.storage import StorageManagementClient
from azure.mgmt.storage.models import (
    BlobContainer,
    BlobServiceProperties,
    CorsRule,
    CorsRules,
    DeleteRetentionPolicy,
    FileServiceProperties,
    QueueServiceProperties,
    TableServiceProperties,
)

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


@pytest.fixture
def account(storage):
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"st{uuid.uuid4().hex[:12]}"
    storage.storage_accounts.begin_create(rg, name, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    return rg, name


def cors():
    return CorsRules(cors_rules=[CorsRule(
        allowed_origins=["https://example.com"], allowed_methods=["GET", "PUT"], max_age_in_seconds=60,
        exposed_headers=["x-ms-meta"], allowed_headers=["*"])])


def rules(props):
    return [(r.allowed_origins, r.allowed_methods, r.max_age_in_seconds) for r in props.cors.cors_rules]


EXPECTED = [(["https://example.com"], ["GET", "PUT"], 60)]


def test_blob_service(storage, account):
    rg, name = account
    ops = storage.blob_services
    assert rules(ops.get_service_properties(rg, name)) == []
    saved = ops.set_service_properties(rg, name, BlobServiceProperties(
        cors=cors(), delete_retention_policy=DeleteRetentionPolicy(enabled=True, days=5)))
    assert rules(saved) == EXPECTED and saved.delete_retention_policy.enabled is True
    got = ops.get_service_properties(rg, name)
    assert rules(got) == EXPECTED and got.delete_retention_policy.days == 5
    assert [p.name for p in ops.list(rg, name)] == ["default"]
    with pytest.raises(ResourceNotFoundError):
        ops.get_service_properties(rg, f"st{uuid.uuid4().hex[:12]}")


def test_file_service(storage, account):
    rg, name = account
    ops = storage.file_services
    assert rules(ops.get_service_properties(rg, name)) == []
    assert rules(ops.set_service_properties(rg, name, FileServiceProperties(cors=cors()))) == EXPECTED
    assert rules(ops.get_service_properties(rg, name)) == EXPECTED
    assert len(list(ops.list(rg, name).value)) == 1
    with pytest.raises(ResourceNotFoundError):
        ops.get_service_properties(rg, f"st{uuid.uuid4().hex[:12]}")


def test_queue_service(storage, account):
    rg, name = account
    ops = storage.queue_services
    assert rules(ops.get_service_properties(rg, name)) == []
    assert rules(ops.set_service_properties(rg, name, QueueServiceProperties(cors=cors()))) == EXPECTED
    assert rules(ops.get_service_properties(rg, name)) == EXPECTED
    assert len(list(ops.list(rg, name).value)) == 1
    with pytest.raises(ResourceNotFoundError):
        ops.get_service_properties(rg, f"st{uuid.uuid4().hex[:12]}")


def test_table_service(storage, account):
    rg, name = account
    ops = storage.table_services
    assert rules(ops.get_service_properties(rg, name)) == []
    assert rules(ops.set_service_properties(rg, name, TableServiceProperties(cors=cors()))) == EXPECTED
    assert rules(ops.get_service_properties(rg, name)) == EXPECTED
    assert len(list(ops.list(rg, name).value)) == 1
    with pytest.raises(ResourceNotFoundError):
        ops.get_service_properties(rg, f"st{uuid.uuid4().hex[:12]}")


def test_blob_containers(storage, account):
    rg, name = account
    ops = storage.blob_containers
    created = ops.create(rg, name, "logs", BlobContainer(public_access="None", metadata={"team": "a"}))
    assert created.name == "logs" and created.public_access == "None" and created.metadata == {"team": "a"}
    assert created.has_immutability_policy is False and created.has_legal_hold is False
    assert created.type == "Microsoft.Storage/storageAccounts/blobServices/containers"

    ops.create(rg, name, "assets", BlobContainer())
    assert [c.name for c in ops.list(rg, name)] == ["assets", "logs"]

    got = ops.get(rg, name, "logs")
    assert got.id == created.id and got.metadata == {"team": "a"}
    changed = ops.update(rg, name, "logs", BlobContainer(public_access="Blob", metadata={"team": "b"}))
    assert changed.public_access == "Blob" and changed.metadata == {"team": "b"}
    assert ops.get(rg, name, "logs").public_access == "Blob"

    ops.delete(rg, name, "logs")
    with pytest.raises(ResourceNotFoundError):
        ops.get(rg, name, "logs")
    ops.delete(rg, name, "logs")
    assert [c.name for c in ops.list(rg, name)] == ["assets"]

    with pytest.raises(ResourceNotFoundError):
        ops.get(rg, f"st{uuid.uuid4().hex[:12]}", "logs")
    with pytest.raises(ResourceNotFoundError):
        ops.create(rg, f"st{uuid.uuid4().hex[:12]}", "logs", BlobContainer())
    for bad in ("ab", "Upper", "has_underscore", "-lead", "a" * 64):
        with pytest.raises(HttpResponseError):
            ops.create(rg, name, bad, BlobContainer())
