"""Authorization at tenant scope, where the path starts at `/providers`."""
# verifies(L2): azure/authorization: RoleDefinitions_ListAtTenant, RoleDefinitions_GetAtTenant, RoleAssignments_ListAtTenant, RoleAssignments_GetAtTenant, RoleAssignments_CreateAtTenant, RoleAssignments_DeleteAtTenant, DenyAssignments_ListAtTenant, DenyAssignments_GetAtTenant
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.authorization import AuthorizationManagementClient
from azure.mgmt.storage import StorageManagementClient

from conftest import start
from test_azure_rbac import ARM, SUB, clients, oid

READER = "acdd72a7-3385-48ef-bd42-f606fba81ae7"
PATH = "/providers/Microsoft.Authorization"


class AzureKeylessCredential:
    def get_token(self, *scopes, **kwargs):
        raise AssertionError("no token is needed")


@pytest.fixture(scope="module")
def https(tmp_path_factory):
    for url in start():
        bundle = tmp_path_factory.mktemp("ca") / "ca.pem"
        bundle.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
        yield url, url.replace("http://", "https://"), str(bundle)


def test_tenant_scope(https, monkeypatch):
    http, url, bundle = https
    cred, auth, _ = clients(url, monkeypatch, bundle, "tenant-admin")
    # The SDK writes an empty scope as `//providers/...`.
    names = {d.role_name: d for d in auth.role_definitions.list("")}
    assert "Reader" in names
    assert names["Reader"].id == f"{PATH}/roleDefinitions/{READER}"
    assert auth.role_definitions.get("", READER).role_name == "Reader"
    found = requests.get(f"{http}{PATH}/roleDefinitions?api-version=2022-04-01",
                         params={"$filter": "roleName eq 'Owner'"}).json()
    assert [d["properties"]["roleName"] for d in found["value"]] == ["Owner"]

    name = str(uuid.uuid4())
    made = auth.role_assignments.create("", name, {"role_definition_id": names["Reader"].id,
                                                    "principal_id": str(uuid.uuid4())})
    assert made.scope == "/" and made.id == f"{PATH}/roleAssignments/{name}"
    assert auth.role_assignments.get("", name).principal_id == made.principal_id
    listed = requests.get(f"{http}{PATH}/roleAssignments?api-version=2022-04-01").json()
    assert [a["name"] for a in listed["value"]] == [name]
    auth.role_assignments.delete("", name)
    with pytest.raises(HttpResponseError) as e:
        auth.role_assignments.get("", name)
    assert e.value.status_code == 404

    assert requests.get(f"{http}{PATH}/denyAssignments?api-version=2022-04-01").json() == {"value": []}
    missing = requests.get(f"{http}{PATH}/denyAssignments/{uuid.uuid4()}?api-version=2022-04-01")
    assert missing.status_code == 404 and missing.json()["error"]["code"] == "DenyAssignmentNotFound"
    # A provider nothing serves is not a blob either.
    unknown = requests.get(f"{http}/providers/Microsoft.Nothing/things?api-version=2020-01-01")
    assert unknown.status_code == 501 and "Microsoft.Nothing" in unknown.json()["error"]["message"]


def test_built_in_roles(https, monkeypatch):
    _, url, bundle = https
    _, auth, _ = clients(url, monkeypatch, bundle, "tenant-admin")
    found = list(auth.role_definitions.list(f"/subscriptions/{SUB}", filter="roleName eq 'Log Analytics Reader'"))
    assert [d.name for d in found] == ["73c42c96-874c-492b-b04d-ab87d138a893"]
    assert found[0].permissions[0].actions[0] == "*/read"
    names = [d.role_name for d in auth.role_definitions.list("")]
    assert len(names) == len(set(names)) and {"AcrPull", "Monitoring Reader", "Key Vault Secrets Officer"} <= set(names)
    assert len({d.name for d in auth.role_definitions.list("")}) == len(names)


def test_a_container_named_providers(https, monkeypatch):
    http, url, bundle = https
    _, _, resources = clients(url, monkeypatch, bundle, "tenant-admin")
    resources.resource_groups.create_or_update("rg", {"location": "eastus"})
    account = f"prov{uuid.uuid4().hex[:10]}"
    StorageManagementClient(AzureKeylessCredential(), SUB, base_url=http,
                            authentication_policy=SansIOHTTPPolicy()).storage_accounts.begin_create(
        "rg", account, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    host = {"Host": f"{account}.blob.core.windows.net", "x-ms-version": "2025-01-05"}
    requests.put(f"{http}/providers?restype=container", headers=host).raise_for_status()
    requests.put(f"{http}{PATH}/roleDefinitions", data=b"blob",
                 headers={**host, "x-ms-blob-type": "BlockBlob"}).raise_for_status()
    assert requests.get(f"{http}{PATH}/roleDefinitions", headers=host).content == b"blob"


def test_allow_and_deny(https, monkeypatch):
    http, url, bundle = https
    cred, auth, _ = clients(url, monkeypatch, bundle, "tenant-reader")
    reader = AuthorizationManagementClient(cred, SUB, base_url=url, credential_scopes=[ARM])
    admin_cred, admin, _ = clients(url, monkeypatch, bundle, "tenant-admin")
    # A role on the subscription does not reach the tenant.
    admin.role_assignments.create(f"/subscriptions/{SUB}", str(uuid.uuid4()), {
        "role_definition_id": f"{PATH}/roleDefinitions/{READER}", "principal_id": oid(cred)})
    # An assignment at all switches RBAC evaluation on.
    admin.role_assignments.create("", str(uuid.uuid4()), {
        "role_definition_id": f"{PATH}/roleDefinitions/{READER}", "principal_id": str(uuid.uuid4())})
    requests.post(f"{http}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        with pytest.raises(HttpResponseError) as e:
            list(reader.role_assignments.list_for_scope(""))
        assert e.value.status_code == 403
        found = list(reader.role_definitions.list("", filter="roleName eq 'Contributor'"))
        assert reader.role_definitions.get_by_id(f"{PATH}/roleDefinitions/{found[0].name}").role_name == "Contributor"
    finally:
        requests.post(f"{http}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
    admin.role_assignments.create("", str(uuid.uuid4()), {
        "role_definition_id": f"{PATH}/roleDefinitions/{READER}", "principal_id": oid(cred)})
    requests.post(f"{http}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        assert list(reader.role_assignments.list_for_scope(""))
    finally:
        requests.post(f"{http}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
