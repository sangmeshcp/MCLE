# verifies(L2): azure/apimanagement: ApiManagementService_CreateOrUpdate, ApiManagementService_Get, ApiManagementService_Update, ApiManagementService_Delete
# verifies(L2): azure/apimanagement: ApiManagementService_ListByResourceGroup
# verifies(L2): azure/apimanagement: DeletedServices_GetByName, DeletedServices_Purge, DeletedServices_ListBySubscription
import pytest
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.apimanagement import ApiManagementClient
from azure.mgmt.apimanagement.models import (
    ApiManagementServiceBaseProperties,
    ApiManagementServiceResource,
    ApiManagementServiceSkuProperties,
    ApiManagementServiceUpdateParameters,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def apim(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-apim", "rg-apim2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    return ApiManagementClient(_UnusedCredential(), SUB, **kw)


def _svc(**kw):
    return ApiManagementServiceResource(
        location="eastus",
        publisher_email="admin@example.com",
        publisher_name="Example",
        sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1),
        **kw,
    )


def test_service_lifecycle(apim):
    s = apim.api_management_service.begin_create_or_update("rg-apim", "svc-a", _svc(tags={"env": "dev"})).result()
    assert s.name == "svc-a" and s.provisioning_state == "Succeeded"
    assert s.gateway_url == "https://svc-a.azure-api.net"
    assert s.sku.name == "Developer" and s.publisher_email == "admin@example.com"
    assert s.tags == {"env": "dev"} and s.created_at_utc

    got = apim.api_management_service.get("rg-apim", "svc-a")
    assert got.id == s.id and got.gateway_url == s.gateway_url
    assert got.type == "Microsoft.ApiManagement/service"

    up = apim.api_management_service.begin_update(
        "rg-apim", "svc-a", ApiManagementServiceUpdateParameters(tags={"env": "prod"}, publisher_name="Renamed")
    ).result()
    assert up.tags == {"env": "prod"} and up.publisher_name == "Renamed"
    assert up.sku.name == "Developer" and up.created_at_utc == s.created_at_utc

    apim.api_management_service.begin_create_or_update("rg-apim", "svc-b", _svc()).result()
    apim.api_management_service.begin_create_or_update("rg-apim2", "svc-c", _svc()).result()
    assert sorted(x.name for x in apim.api_management_service.list_by_resource_group("rg-apim")) == ["svc-a", "svc-b"]
    assert [x.name for x in apim.api_management_service.list_by_resource_group("rg-apim2")] == ["svc-c"]

    with pytest.raises(ResourceNotFoundError):
        apim.api_management_service.get("rg-apim", "missing")
    with pytest.raises(ResourceNotFoundError):
        apim.api_management_service.begin_update(
            "rg-apim", "missing", ApiManagementServiceUpdateParameters(tags={"a": "b"})
        ).result()

    apim.api_management_service.begin_delete("rg-apim", "svc-b").result()
    apim.deleted_services.begin_purge("svc-b", "eastus").result()
    with pytest.raises(ResourceNotFoundError):
        apim.api_management_service.get("rg-apim", "svc-b")
    assert [x.name for x in apim.api_management_service.list_by_resource_group("rg-apim")] == ["svc-a"]
    with pytest.raises(ResourceNotFoundError):
        apim.api_management_service.begin_delete("rg-apim", "svc-b").result()


def test_service_validation(apim):
    with pytest.raises(HttpResponseError) as e:
        apim.api_management_service.begin_create_or_update("rg-apim", "bad_name!", _svc()).result()
    assert e.value.status_code == 400
    with pytest.raises(HttpResponseError) as e:
        apim.api_management_service.begin_create_or_update(
            "rg-apim", "no-publisher", ApiManagementServiceResource(
                location="eastus", publisher_email="", publisher_name="n",
                sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1))
        ).result()
    assert e.value.status_code == 400
    with pytest.raises(HttpResponseError) as e:
        apim.api_management_service.begin_create_or_update(
            "rg-apim", "no-sku", ApiManagementServiceResource(
                location="eastus", publisher_email="a@example.com", publisher_name="n",
                sku=ApiManagementServiceSkuProperties(name="", capacity=1))
        ).result()
    assert e.value.status_code == 400


def test_soft_delete_purge_and_restore(apim):
    apim.api_management_service.begin_create_or_update("rg-apim", "soft-a", _svc()).result()
    apim.api_management_service.begin_create_or_update("rg-apim", "soft-b", _svc()).result()
    apim.api_management_service.begin_delete("rg-apim", "soft-a").result()
    apim.api_management_service.begin_delete("rg-apim", "soft-b").result()

    d = apim.deleted_services.get_by_name("soft-a", "eastus")
    assert d.name == "soft-a" and d.service_id.lower().endswith("/service/soft-a")
    assert d.deletion_date and d.scheduled_purge_date
    names = sorted(x.name for x in apim.deleted_services.list_by_subscription())
    assert names == ["soft-a", "soft-b"]

    with pytest.raises(ResourceExistsError):
        apim.api_management_service.begin_create_or_update("rg-apim", "soft-a", _svc()).result()

    restored = apim.api_management_service.begin_create_or_update(
        "rg-apim", "soft-b", _svc(restore=True, tags={"back": "yes"})
    ).result()
    assert restored.name == "soft-b" and restored.provisioning_state == "Succeeded"
    assert apim.api_management_service.get("rg-apim", "soft-b").name == "soft-b"

    apim.deleted_services.begin_purge("soft-a", "eastus").result()
    with pytest.raises(ResourceNotFoundError):
        apim.deleted_services.get_by_name("soft-a", "eastus")
    assert list(apim.deleted_services.list_by_subscription()) == []
    with pytest.raises(ResourceNotFoundError):
        apim.deleted_services.begin_purge("soft-a", "eastus").result()
    with pytest.raises(ResourceNotFoundError):
        apim.deleted_services.get_by_name("never-existed", "eastus")

    apim.api_management_service.begin_create_or_update("rg-apim", "soft-a", _svc()).result()
    assert apim.api_management_service.get("rg-apim", "soft-a").name == "soft-a"
