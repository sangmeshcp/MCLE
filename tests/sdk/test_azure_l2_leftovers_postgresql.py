# verifies(L2): azure/postgresql: AdministratorsMicrosoftEntra_CreateOrUpdate, AdministratorsMicrosoftEntra_Get, AdministratorsMicrosoftEntra_Delete, AdministratorsMicrosoftEntra_ListByServer
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.postgresqlflexibleservers import PostgreSQLManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-pg-entra"
TENANT = "11111111-1111-1111-1111-111111111111"
OID_A = "22222222-2222-2222-2222-222222222222"
OID_B = "33333333-3333-3333-3333-333333333333"
OID_C = "44444444-4444-4444-4444-444444444444"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def pg(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    c = PostgreSQLManagementClient(_UnusedCredential(), SUB, **kw)
    c.servers.begin_create_or_update(RG, "entra-srv", {
        "location": "eastus", "sku": {"name": "Standard_B1ms", "tier": "Burstable"},
        "properties": {"administratorLogin": "adm", "administratorLoginPassword": "Passw0rd!1", "version": "16"}}).result()
    return c


def _admin(name="alice@example.com", kind="User", tenant=TENANT):
    props = {"principalName": name, "principalType": kind}
    if tenant:
        props["tenantId"] = tenant
    return {"properties": props}


def _p(a):
    return getattr(a, "properties", None) or a


def test_entra_admin_lifecycle(pg):
    ops = pg.administrators_microsoft_entra
    a = ops.begin_create_or_update(RG, "entra-srv", OID_A, _admin()).result()
    assert a.name == OID_A and _p(a).principal_name == "alice@example.com"
    assert _p(a).principal_type == "User" and _p(a).tenant_id == TENANT and _p(a).object_id == OID_A
    assert a.type.endswith("flexibleServers/administrators")

    got = ops.get(RG, "entra-srv", OID_A)
    assert _p(got).principal_name == "alice@example.com" and _p(got).object_id == OID_A

    ops.begin_create_or_update(RG, "entra-srv", OID_B, _admin("ops-group", "Group")).result()
    assert sorted(x.name for x in ops.list_by_server(RG, "entra-srv")) == [OID_A, OID_B]

    changed = ops.begin_create_or_update(RG, "entra-srv", OID_A, _admin("alice2@example.com")).result()
    assert _p(changed).principal_name == "alice2@example.com"
    assert len(list(ops.list_by_server(RG, "entra-srv"))) == 2

    ops.begin_delete(RG, "entra-srv", OID_A).result()
    with pytest.raises(ResourceNotFoundError):
        ops.get(RG, "entra-srv", OID_A)
    assert [x.name for x in ops.list_by_server(RG, "entra-srv")] == [OID_B]
    ops.begin_delete(RG, "entra-srv", OID_A).result()


def test_entra_admin_errors(pg):
    pg.servers.begin_create_or_update(RG, "entra-err", {
        "location": "eastus", "sku": {"name": "Standard_B1ms", "tier": "Burstable"},
        "properties": {"administratorLogin": "adm", "administratorLoginPassword": "Passw0rd!1", "version": "16"}}).result()
    ops = pg.administrators_microsoft_entra
    with pytest.raises(ResourceNotFoundError):
        ops.begin_create_or_update(RG, "no-such-server", OID_C, _admin()).result()
    with pytest.raises(ResourceNotFoundError):
        ops.get(RG, "no-such-server", OID_C)
    with pytest.raises(ResourceNotFoundError):
        list(ops.list_by_server(RG, "no-such-server"))
    with pytest.raises(ResourceNotFoundError):
        ops.get(RG, "entra-err", OID_C)
    for bad in (
        _admin("x", "Robot"),
        _admin("", "User"),
        _admin("x", "User", "not-a-guid"),
        _admin("x", "User", None),
    ):
        with pytest.raises(HttpResponseError) as e:
            ops.begin_create_or_update(RG, "entra-err", OID_C, bad).result()
        assert e.value.status_code == 400
    with pytest.raises(HttpResponseError) as e:
        ops.begin_create_or_update(RG, "entra-err", "not-a-guid", _admin()).result()
    assert e.value.status_code == 400
    assert list(ops.list_by_server(RG, "entra-err")) == []


def test_entra_admins_removed_with_server(pg):
    pg.servers.begin_create_or_update(RG, "entra-del", {
        "location": "eastus", "sku": {"name": "Standard_B1ms", "tier": "Burstable"},
        "properties": {"administratorLogin": "adm", "administratorLoginPassword": "Passw0rd!1", "version": "16"}}).result()
    pg.administrators_microsoft_entra.begin_create_or_update(RG, "entra-del", OID_A, _admin()).result()
    pg.servers.begin_delete(RG, "entra-del").result()
    with pytest.raises(ResourceNotFoundError):
        pg.administrators_microsoft_entra.get(RG, "entra-del", OID_A)
