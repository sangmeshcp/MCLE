# verifies(L2): azure/keyvault: Vaults_CreateOrUpdate, Vaults_Get, Vaults_Update, Vaults_Delete, Vaults_ListBySubscription, Vaults_ListByResourceGroup
# verifies(L2): azure/keyvault: Vaults_UpdateAccessPolicy, Vaults_CheckNameAvailability
# verifies(L2): azure/keyvault: Vaults_GetDeleted, Vaults_ListDeleted, Vaults_PurgeDeleted
import warnings

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.resource.resources import ResourceManagementClient

with warnings.catch_warnings():
    warnings.simplefilter("ignore", SyntaxWarning)
    from azure.mgmt.keyvault import KeyVaultManagementClient
    from azure.mgmt.keyvault.models import (
        AccessPolicyEntry,
        Permissions,
        Sku,
        VaultAccessPolicyParameters,
        VaultAccessPolicyProperties,
        VaultCheckNameAvailabilityParameters,
        VaultCreateOrUpdateParameters,
        VaultPatchParameters,
        VaultPatchProperties,
        VaultProperties,
    )

SUB = "00000000-0000-0000-0000-000000000000"
TENANT = "11111111-1111-1111-1111-111111111111"
OBJ_A = "aaaaaaaa-0000-0000-0000-000000000001"
OBJ_B = "bbbbbbbb-0000-0000-0000-000000000002"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def kv(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-kv", "rg-kv2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    return KeyVaultManagementClient(_UnusedCredential(), SUB, **kw)


def _policy(obj, secrets=("get",)):
    return AccessPolicyEntry(tenant_id=TENANT, object_id=obj, permissions=Permissions(secrets=list(secrets)))


def _vault(policies=(), **props):
    return VaultCreateOrUpdateParameters(
        location="eastus", tags={"env": "dev"},
        properties=VaultProperties(
            tenant_id=TENANT, sku=Sku(family="A", name="standard"), access_policies=list(policies), **props))


def _secrets(vault, obj):
    return [list(p.permissions.secrets or []) for p in vault.properties.access_policies if p.object_id == obj]


def test_vault_lifecycle(kv):
    v = kv.vaults.begin_create_or_update("rg-kv", "vault-one", _vault([_policy(OBJ_A)])).result()
    assert v.name == "vault-one" and v.location == "eastus" and v.tags == {"env": "dev"}
    assert v.properties.vault_uri == "https://vault-one.vault.azure.net/"
    assert v.properties.tenant_id == TENANT and v.properties.sku.name == "standard"
    assert v.id.endswith("/resourceGroups/rg-kv/providers/Microsoft.KeyVault/vaults/vault-one")

    got = kv.vaults.get("rg-kv", "vault-one")
    assert got.properties.vault_uri == v.properties.vault_uri and _secrets(got, OBJ_A) == [["get"]]

    upd = kv.vaults.update("rg-kv", "vault-one", VaultPatchParameters(
        tags={"env": "prod"}, properties=VaultPatchProperties(enabled_for_deployment=True)))
    assert upd.tags == {"env": "prod"} and upd.properties.enabled_for_deployment is True
    again = kv.vaults.get("rg-kv", "vault-one")
    assert again.properties.enabled_for_deployment is True and _secrets(again, OBJ_A) == [["get"]]

    kv.vaults.begin_create_or_update("rg-kv", "vault-two", _vault()).result()
    kv.vaults.begin_create_or_update("rg-kv2", "vault-three", _vault()).result()
    assert sorted(x.name for x in kv.vaults.list_by_resource_group("rg-kv")) == ["vault-one", "vault-two"]
    assert [x.name for x in kv.vaults.list_by_resource_group("rg-kv2")] == ["vault-three"]
    assert {"vault-one", "vault-two", "vault-three"} <= {x.name for x in kv.vaults.list_by_subscription()}

    with pytest.raises(ResourceNotFoundError):
        kv.vaults.get("rg-kv", "missing")
    with pytest.raises(ResourceNotFoundError):
        kv.vaults.update("rg-kv", "missing", VaultPatchParameters(tags={"a": "b"}))

    kv.vaults.delete("rg-kv", "vault-two")
    with pytest.raises(ResourceNotFoundError):
        kv.vaults.get("rg-kv", "vault-two")
    assert [x.name for x in kv.vaults.list_by_resource_group("rg-kv")] == ["vault-one"]


def test_vault_validation(kv):
    for bad in ("ab", "a" * 25, "1vault", "-vault", "vault--x", "vault_x", "vault-"):
        with pytest.raises(HttpResponseError):
            kv.vaults.begin_create_or_update("rg-kv", bad, _vault()).result()
    with pytest.raises(HttpResponseError):
        kv.vaults.begin_create_or_update("rg-kv", "no-tenant", VaultCreateOrUpdateParameters(
            location="eastus", properties=VaultProperties(sku=Sku(family="A", name="standard"), tenant_id=""))).result()


def test_access_policies(kv):
    kv.vaults.begin_create_or_update("rg-kv", "policy-vault", _vault([_policy(OBJ_A)])).result()

    def edit(kind, *policies):
        return kv.vaults.update_access_policy("rg-kv", "policy-vault", kind, VaultAccessPolicyParameters(
            properties=VaultAccessPolicyProperties(access_policies=list(policies))))

    r = edit("add", _policy(OBJ_A, ("list",)), _policy(OBJ_B, ("set",)))
    assert r.properties.access_policies and len(r.properties.access_policies) == 2
    v = kv.vaults.get("rg-kv", "policy-vault")
    assert sorted(_secrets(v, OBJ_A)[0]) == ["get", "list"] and _secrets(v, OBJ_B) == [["set"]]

    edit("replace", _policy(OBJ_A, ("delete",)))
    v = kv.vaults.get("rg-kv", "policy-vault")
    assert _secrets(v, OBJ_A) == [["delete"]] and _secrets(v, OBJ_B) == [["set"]]

    edit("remove", _policy(OBJ_B))
    v = kv.vaults.get("rg-kv", "policy-vault")
    assert _secrets(v, OBJ_B) == [] and len(v.properties.access_policies) == 1

    with pytest.raises(ResourceNotFoundError):
        kv.vaults.update_access_policy("rg-kv", "missing", "add", VaultAccessPolicyParameters(
            properties=VaultAccessPolicyProperties(access_policies=[_policy(OBJ_A)])))
    with pytest.raises(HttpResponseError):
        edit("bogus", _policy(OBJ_A))


def test_check_name_availability(kv):
    def check(name):
        return kv.vaults.check_name_availability(
            VaultCheckNameAvailabilityParameters(name=name, type="Microsoft.KeyVault/vaults"))

    kv.vaults.begin_create_or_update("rg-kv", "taken-name", _vault()).result()
    assert check("fresh-name").name_available is True
    r = check("taken-name")
    assert r.name_available is False and r.reason == "AlreadyExists" and r.message
    assert check("TAKEN-NAME").name_available is False
    bad = check("1bad")
    assert bad.name_available is False and bad.reason == "AccountNameInvalid"


def test_soft_delete_and_purge(kv):
    kv.vaults.begin_create_or_update("rg-kv", "soft-a", _vault(soft_delete_retention_in_days=30)).result()
    kv.vaults.begin_create_or_update("rg-kv", "soft-b", _vault()).result()
    kv.vaults.delete("rg-kv", "soft-a")
    kv.vaults.delete("rg-kv", "soft-b")

    d = kv.vaults.get_deleted("soft-a", "eastus")
    assert d.name == "soft-a" and d.properties.vault_id.endswith("/vaults/soft-a")
    assert d.properties.deletion_date and d.properties.scheduled_purge_date
    assert (d.properties.scheduled_purge_date - d.properties.deletion_date).days == 30
    assert {"soft-a", "soft-b"} <= {x.name for x in kv.vaults.list_deleted()}
    assert kv.vaults.check_name_availability(
        VaultCheckNameAvailabilityParameters(name="soft-a", type="Microsoft.KeyVault/vaults")).name_available is False

    kv.vaults.begin_purge_deleted("soft-a", "eastus").result()
    with pytest.raises(ResourceNotFoundError):
        kv.vaults.get_deleted("soft-a", "eastus")
    names = {x.name for x in kv.vaults.list_deleted()}
    assert "soft-a" not in names and "soft-b" in names
    with pytest.raises(ResourceNotFoundError):
        kv.vaults.begin_purge_deleted("soft-a", "eastus").result()
    assert kv.vaults.check_name_availability(
        VaultCheckNameAvailabilityParameters(name="soft-a", type="Microsoft.KeyVault/vaults")).name_available is True

    kv.vaults.begin_create_or_update("rg-kv", "soft-b", _vault()).result()
    with pytest.raises(ResourceNotFoundError):
        kv.vaults.get_deleted("soft-b", "eastus")
