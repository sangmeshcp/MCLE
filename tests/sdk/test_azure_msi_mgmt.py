# verifies(L2): azure/msi: UserAssignedIdentities_CreateOrUpdate, UserAssignedIdentities_Get, UserAssignedIdentities_Update, UserAssignedIdentities_Delete
# verifies(L2): azure/msi: UserAssignedIdentities_ListBySubscription, UserAssignedIdentities_ListByResourceGroup
# verifies(L2): azure/msi: FederatedIdentityCredentials_CreateOrUpdate, FederatedIdentityCredentials_Get, FederatedIdentityCredentials_Delete, FederatedIdentityCredentials_List
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.msi import ManagedServiceIdentityClient
from azure.mgmt.msi.models import FederatedIdentityCredential, Identity, IdentityUpdate
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-msi"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def msi(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return ManagedServiceIdentityClient(_UnusedCredential(), SUB, **kw)


def test_user_assigned_identities(msi):
    ident = msi.user_assigned_identities.create_or_update(RG, "app-id", Identity(location="eastus", tags={"env": "t"}))
    assert ident.name == "app-id" and ident.client_id and ident.principal_id and ident.tenant_id
    got = msi.user_assigned_identities.get(RG, "app-id")
    assert got.client_id == ident.client_id and got.tags == {"env": "t"}
    up = msi.user_assigned_identities.update(RG, "app-id", IdentityUpdate(tags={"env": "u"}))
    assert up.tags == {"env": "u"} and up.principal_id == ident.principal_id
    assert "app-id" in [i.name for i in msi.user_assigned_identities.list_by_resource_group(RG)]
    assert "app-id" in [i.name for i in msi.user_assigned_identities.list_by_subscription()]
    msi.user_assigned_identities.delete(RG, "app-id")
    with pytest.raises(ResourceNotFoundError):
        msi.user_assigned_identities.get(RG, "app-id")


def test_federated_credentials(msi):
    msi.user_assigned_identities.create_or_update(RG, "wl-id", Identity(location="eastus"))
    fc = msi.federated_identity_credentials.create_or_update(RG, "wl-id", "gh", FederatedIdentityCredential(
        issuer="https://token.actions.githubusercontent.com", subject="repo:org/app:ref:refs/heads/main",
        audiences=["api://AzureADTokenExchange"]))
    assert fc.name == "gh" and fc.subject.startswith("repo:")
    assert msi.federated_identity_credentials.get(RG, "wl-id", "gh").issuer.startswith("https://token.")
    assert [c.name for c in msi.federated_identity_credentials.list(RG, "wl-id")] == ["gh"]
    msi.federated_identity_credentials.delete(RG, "wl-id", "gh")
    with pytest.raises(ResourceNotFoundError):
        msi.federated_identity_credentials.get(RG, "wl-id", "gh")
    msi.user_assigned_identities.delete(RG, "wl-id")
    with pytest.raises(ResourceNotFoundError):
        msi.federated_identity_credentials.get(RG, "wl-id", "gh")
