# verifies(L2): azure/arm: ResourceGroups_CreateOrUpdate, ResourceGroups_Get, ResourceGroups_CheckExistence, ResourceGroups_Update, ResourceGroups_List, ResourceGroups_Delete
# verifies(L2): azure/arm: Resources_CreateOrUpdate, Resources_Get, Resources_CheckExistence, Resources_Update, Resources_Delete
# verifies(L2): azure/arm: Resources_List, Resources_ListByResourceGroup, Providers_List
# verifies(L2): azure/arm: Resources_ListBySubscriptionAndType
# verifies(L1): azure/arm: Providers_Get, Providers_Register
"""Resource groups, untyped resources and providers, through the Resource Manager SDK."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.network import NetworkManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def client(mcle):
    return ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def test_resource_groups(client):
    groups, run = client.resource_groups, uuid.uuid4().hex[:8]
    name = f"rg-{run}"
    assert not groups.check_existence(name)
    with pytest.raises(HttpResponseError):
        groups.create_or_update(name, {})
    made = groups.create_or_update(name, {"location": "eastus", "tags": {"run": run}})
    assert made.properties.provisioning_state == "Succeeded"
    assert groups.check_existence(name) and groups.get(name.upper()).location == "eastus"
    groups.create_or_update(f"{name}-b", {"location": "westus", "tags": {"run": "other"}})
    assert [g.name for g in groups.list(filter=f"tagName eq 'run' and tagValue eq '{run}'")] == [name]
    paged = [g.name for g in groups.list(top=1)]
    assert {name, f"{name}-b"} <= set(paged) and len(paged) == len(set(paged))
    with pytest.raises(HttpResponseError):
        list(groups.list(filter="startswith(name,'rg')"))
    assert groups.update(name, {"tags": {"run": run, "more": "1"}}).tags["more"] == "1"
    groups.begin_delete(name).result()
    assert not groups.check_existence(name)
    with pytest.raises(ResourceNotFoundError):
        groups.get(name)
    with pytest.raises(ResourceNotFoundError):
        groups.begin_delete(name).result()


def test_resources(client):
    resources, run = client.resources, uuid.uuid4().hex[:8]
    group = f"rg-res-{run}"
    client.resource_groups.create_or_update(group, {"location": "eastus"})
    where = (group, "Contoso.Widgets", "", "widgets", "one")
    version = "2024-01-01"
    assert not resources.check_existence(*where, api_version=version)
    resources.begin_create_or_update(
        *where, parameters={"location": "eastus", "tags": {"a": "1"}, "properties": {"size": 1, "kept": True}},
        api_version=version).result()
    resources.begin_create_or_update(
        group, "Contoso.Widgets", "", "gadgets", "two", parameters={"location": "westus"}, api_version=version).result()
    assert resources.check_existence(*where, api_version=version)
    got = resources.get(*where, api_version=version)
    assert got.type == "Contoso.Widgets/widgets" and got.properties["size"] == 1
    resources.begin_update(*where, parameters={"properties": {"size": 2}}, api_version=version).result()
    patched = resources.get(*where, api_version=version).properties
    assert patched["size"] == 2 and patched["kept"] is True
    assert sorted(r.name for r in resources.list_by_resource_group(group)) == ["one", "two"]
    only = resources.list_by_resource_group(group, filter="resourceType eq 'Contoso.Widgets/gadgets'")
    assert [r.name for r in only] == ["two"]
    mine = [r.name for r in resources.list(filter=f"resourceGroup eq '{group}' and location eq 'eastus'")]
    assert mine == ["one"]
    resources.begin_delete(*where, api_version=version).result()
    with pytest.raises(ResourceNotFoundError):
        resources.get(*where, api_version=version)
    with pytest.raises(ResourceNotFoundError):
        resources.get("rg-absent", "Contoso.Widgets", "", "widgets", "one", api_version=version)


def test_providers(client):
    listed = {p.namespace for p in client.providers.list()}
    assert "Microsoft.Storage" in listed
    assert client.providers.get("Microsoft.Storage").registration_state == "Registered"
    assert client.providers.register("Microsoft.Storage").namespace == "Microsoft.Storage"


def test_resources_by_type(mcle, client):
    """A management client's subscription-wide list of a generic type."""
    network = NetworkManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    run = uuid.uuid4().hex[:8]
    for group in (f"rg-a-{run}", f"rg-b-{run}"):
        client.resource_groups.create_or_update(group, {"location": "eastus"})
        network.public_ip_addresses.begin_create_or_update(group, f"ip-{group}", {"location": "eastus"}).result()
    network.network_security_groups.begin_create_or_update(f"rg-a-{run}", f"nsg-{run}", {"location": "eastus"}).result()
    listed = [ip.name for ip in network.public_ip_addresses.list_all() if run in ip.name]
    assert sorted(listed) == [f"ip-rg-a-{run}", f"ip-rg-b-{run}"]
    assert [n.name for n in network.network_security_groups.list_all() if run in n.name] == [f"nsg-{run}"]


def test_resources_by_type_access(https, monkeypatch):
    reader = holder(https, monkeypatch, "Reader", NetworkManagementClient)
    nobody = holder(https, monkeypatch, "Key Vault Secrets User", NetworkManagementClient)
    with Enforced(https[0]):
        list(reader.public_ip_addresses.list_all())
        with pytest.raises(HttpResponseError) as e:
            list(nobody.public_ip_addresses.list_all())
        assert e.value.status_code == 403
