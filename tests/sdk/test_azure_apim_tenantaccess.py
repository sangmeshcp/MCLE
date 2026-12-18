# verifies(L2): azure/apimanagement: TenantAccess_Get, TenantAccess_GetEntityTag, TenantAccess_Create, TenantAccess_Update
# verifies(L2): azure/apimanagement: TenantAccess_ListSecrets, TenantAccess_RegeneratePrimaryKey, TenantAccess_RegenerateSecondaryKey
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.apimanagement import ApiManagementClient
from azure.mgmt.apimanagement.models import (
    AccessInformationCreateParameters,
    AccessInformationUpdateParameters,
    ApiManagementServiceResource,
    ApiManagementServiceSkuProperties,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-apim-tenant"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def apim(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        RG, {"location": "eastus"}
    )
    client = ApiManagementClient(_UnusedCredential(), SUB, **kw)
    client.api_management_service.begin_create_or_update(
        RG,
        "svc-tenant",
        ApiManagementServiceResource(
            location="eastus",
            sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1),
            publisher_email="ops@example.com",
            publisher_name="ops",
        ),
    ).result()
    return client


def test_tenant_access_lifecycle(apim):
    t = apim.tenant_access
    got = t.get(RG, "svc-tenant", "access")
    assert got.enabled is False and got.id.endswith("/service/svc-tenant/tenant/access")
    assert t.get_entity_tag(RG, "svc-tenant", "access") is True

    t.create(RG, "svc-tenant", "access", "*", AccessInformationCreateParameters(principal_id="p1", enabled=True))
    got = t.get(RG, "svc-tenant", "access")
    assert got.enabled is True
    assert not getattr(got, "primary_key", None)

    t.update(RG, "svc-tenant", "access", "*", AccessInformationUpdateParameters(enabled=False))
    assert t.get(RG, "svc-tenant", "access").enabled is False

    with pytest.raises(ResourceNotFoundError):
        t.get(RG, "missing-svc", "access")
    with pytest.raises(ResourceNotFoundError):
        t.get_entity_tag(RG, "missing-svc", "access")
    with pytest.raises(ResourceNotFoundError):
        t.create(RG, "missing-svc", "access", "*", AccessInformationCreateParameters(enabled=True))
    with pytest.raises(ResourceNotFoundError):
        t.update(RG, "missing-svc", "access", "*", AccessInformationUpdateParameters(enabled=True))


def test_tenant_access_secrets_and_regeneration(apim):
    t = apim.tenant_access
    first = t.list_secrets(RG, "svc-tenant", "access")
    assert first.primary_key and first.secondary_key
    assert first.primary_key != first.secondary_key
    assert t.list_secrets(RG, "svc-tenant", "access").primary_key == first.primary_key

    t.regenerate_primary_key(RG, "svc-tenant", "access")
    second = t.list_secrets(RG, "svc-tenant", "access")
    assert second.primary_key != first.primary_key
    assert second.secondary_key == first.secondary_key

    t.regenerate_secondary_key(RG, "svc-tenant", "access")
    third = t.list_secrets(RG, "svc-tenant", "access")
    assert third.secondary_key != second.secondary_key
    assert third.primary_key == second.primary_key

    git = t.list_secrets(RG, "svc-tenant", "gitAccess")
    assert git.primary_key != third.primary_key

    with pytest.raises(ResourceNotFoundError):
        t.list_secrets(RG, "missing-svc", "access")
    with pytest.raises(ResourceNotFoundError):
        t.regenerate_primary_key(RG, "missing-svc", "access")
    with pytest.raises(ResourceNotFoundError):
        t.regenerate_secondary_key(RG, "missing-svc", "access")
