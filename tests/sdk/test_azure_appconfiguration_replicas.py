# verifies(L2): azure/appconfiguration: Replicas_Create, Replicas_Get, Replicas_ListByConfigurationStore, Replicas_Delete
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.appconfiguration import AppConfigurationManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-replicas"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def mgmt(mcle):
    return AppConfigurationManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


@pytest.fixture
def store(mgmt):
    name = f"rs{uuid.uuid4().hex[:8]}"
    mgmt.configuration_stores.begin_create(
        RG, name, {"location": "eastus", "sku": {"name": "standard"}}).result()
    return name


def test_replica_lifecycle(mgmt, store):
    assert list(mgmt.replicas.list_by_configuration_store(RG, store)) == []

    west = mgmt.replicas.begin_create(RG, store, "west", {"location": "westus"}).result()
    assert west.name == "west" and west.location == "westus" and west.provisioning_state == "Succeeded"
    assert west.type == "Microsoft.AppConfiguration/configurationStores/replicas"
    assert west.id.endswith(f"/configurationStores/{store}/replicas/west")
    assert west.endpoint == f"https://{store}-west.azconfig.io"

    mgmt.replicas.begin_create(RG, store, "north", {"location": "northeurope"}).result()
    assert mgmt.replicas.get(RG, store, "west").location == "westus"
    assert sorted(r.name for r in mgmt.replicas.list_by_configuration_store(RG, store)) == ["north", "west"]

    again = mgmt.replicas.begin_create(RG, store, "west", {"location": "westus"}).result()
    assert again.id == west.id
    assert len(list(mgmt.replicas.list_by_configuration_store(RG, store))) == 2

    mgmt.replicas.begin_delete(RG, store, "west").result()
    with pytest.raises(ResourceNotFoundError):
        mgmt.replicas.get(RG, store, "west")
    assert [r.name for r in mgmt.replicas.list_by_configuration_store(RG, store)] == ["north"]


def test_replica_errors(mgmt, store):
    ghost = f"ghost{uuid.uuid4().hex[:6]}"
    with pytest.raises(ResourceNotFoundError):
        mgmt.replicas.begin_create(RG, ghost, "west", {"location": "westus"}).result()
    with pytest.raises(ResourceNotFoundError):
        list(mgmt.replicas.list_by_configuration_store(RG, ghost))
    with pytest.raises(ResourceNotFoundError):
        mgmt.replicas.get(RG, store, "absent")
    with pytest.raises(HttpResponseError) as bad:
        mgmt.replicas.begin_create(RG, store, "-bad-", {"location": "westus"}).result()
    assert bad.value.status_code == 400
    with pytest.raises(HttpResponseError):
        mgmt.replicas.begin_create(RG, store, "x" * 51, {"location": "westus"}).result()


def test_replicas_do_not_outlive_the_store(mgmt, store):
    mgmt.replicas.begin_create(RG, store, "west", {"location": "westus"}).result()
    mgmt.configuration_stores.begin_delete(RG, store).result()
    with pytest.raises(ResourceNotFoundError):
        mgmt.replicas.get(RG, store, "west")
