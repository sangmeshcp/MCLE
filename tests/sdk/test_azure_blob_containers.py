# verifies(L2): azure/blob: Container_Create, Container_Delete, Container_GetProperties, Container_SetMetadata
"""Containers created through the Blob data plane are the ones the management plane lists."""
import uuid

import pytest
from azure.core.credentials import AzureNamedKeyCredential
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.storage.blob import BlobServiceClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-blobc"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def test_container_lifecycle(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        RG, {"location": "eastus"})
    storage = StorageManagementClient(_UnusedCredential(), SUB, **kw)
    account = f"blobc{uuid.uuid4().hex[:10]}"
    storage.storage_accounts.begin_create(
        RG, account, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    listed = storage.storage_accounts.list_keys(RG, account)
    # `keys` was renamed `keys_property` in newer releases.
    key = (listed.keys_property if hasattr(listed, "keys_property") else listed.keys)[0].value
    service = BlobServiceClient(
        f"http://{account}.blob.core.windows.net", AzureNamedKeyCredential(account, key))

    def call(method, *args, **kwargs):
        return method(*args, proxies={"http": mcle}, **kwargs)

    box = service.get_container_client("box")
    call(box.create_container, metadata={"owner": "a"})
    with pytest.raises(ResourceExistsError):
        call(box.create_container)
    got = call(box.get_container_properties)
    assert got.metadata == {"owner": "a"} and got.lease.state == "available"
    assert storage.blob_containers.get(RG, account, "box").metadata == {"owner": "a"}
    call(box.set_container_metadata, {"owner": "b"})
    assert call(box.get_container_properties).metadata == {"owner": "b"}

    with pytest.raises(HttpResponseError):
        call(service.get_container_client("Bad_Name").create_container)
    with pytest.raises(HttpResponseError) as e:
        call(service.get_container_client("open").create_container, public_access="blob")
    assert e.value.status_code == 409
    with pytest.raises(ResourceNotFoundError):
        call(service.get_container_client("absent").get_container_properties)

    call(box.upload_blob, "x", b"data")
    call(box.delete_container)
    with pytest.raises(ResourceNotFoundError):
        call(box.get_container_properties)
    call(box.create_container)
    assert list(call(box.list_blobs)) == []


@pytest.mark.parametrize("delete", ["container", "account", "group"])
def test_deleting_through_the_control_plane_deletes_the_blobs(mcle, delete):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    groups = ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups
    storage = StorageManagementClient(_UnusedCredential(), SUB, **kw)
    account = f"blobp{uuid.uuid4().hex[:10]}"
    group = f"rg-{account}"

    def make():
        groups.create_or_update(group, {"location": "eastus"})
        storage.storage_accounts.begin_create(
            group, account, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
        storage.blob_containers.create(group, account, "box", {})
        listed = storage.storage_accounts.list_keys(group, account)
        key = (listed.keys_property if hasattr(listed, "keys_property") else listed.keys)[0].value
        service = BlobServiceClient(
            f"http://{account}.blob.core.windows.net", AzureNamedKeyCredential(account, key))
        return service.get_container_client("box")

    box = make()
    box.get_blob_client("kept").upload_blob(b"old", proxies={"http": mcle})
    if delete == "container":
        storage.blob_containers.delete(group, account, "box")
    elif delete == "account":
        storage.storage_accounts.delete(group, account)
    else:
        groups.begin_delete(group).result()
    box = make()
    assert list(box.list_blobs(proxies={"http": mcle})) == []
    with pytest.raises(ResourceNotFoundError):
        box.get_blob_client("kept").download_blob(proxies={"http": mcle})
