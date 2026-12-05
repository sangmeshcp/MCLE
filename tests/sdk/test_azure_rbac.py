# verifies(L2): azure/authorization: RoleAssignments_Create, RoleAssignments_Get, RoleAssignments_Delete, RoleAssignments_ListForScope, RoleAssignments_ListForSubscription, RoleAssignments_ListForResourceGroup
# verifies(L2): azure/authorization: RoleDefinitions_Get, RoleDefinitions_List, RoleDefinitions_CreateOrUpdate, RoleDefinitions_Delete
import base64
import json
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError
from azure.identity import ClientSecretCredential
from azure.mgmt.authorization import AuthorizationManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

from conftest import start

SUB = "00000000-0000-0000-0000-000000000000"
TENANT = "11111111-1111-1111-1111-111111111111"
ARM = "https://management.azure.com/.default"
RG = f"/subscriptions/{SUB}/resourceGroups/rbac"


def oid(cred):
    body = cred.get_token(ARM).token.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(body + "=" * (-len(body) % 4)))["oid"]


@pytest.fixture(scope="module")
def https(tmp_path_factory):
    # Own emulator: role assignments switch RBAC evaluation on for the whole sandbox.
    for url in start():
        import urllib.request
        bundle = tmp_path_factory.mktemp("ca") / "ca.pem"
        bundle.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        yield url, url.replace("http://", "https://"), str(bundle)


def clients(https_url, monkeypatch, bundle, app):
    monkeypatch.setenv("REQUESTS_CA_BUNDLE", bundle)
    cred = ClientSecretCredential(TENANT, app, "secret", authority=https_url, disable_instance_discovery=True)
    kw = dict(base_url=https_url, credential_scopes=[ARM])
    return cred, AuthorizationManagementClient(cred, SUB, **kw), ResourceManagementClient(cred, SUB, **kw)


def test_role_definitions_and_assignments(https, monkeypatch):
    http, url, bundle = https
    cred, auth, res = clients(url, monkeypatch, bundle, "admin-app")
    res.resource_groups.create_or_update("rbac", {"location": "eastus"})
    reader = list(auth.role_definitions.list(RG, filter="roleName eq 'Reader'"))
    assert [r.role_name for r in reader] == ["Reader"] and reader[0].role_type == "BuiltInRole"
    assert auth.role_definitions.get(RG, reader[0].name).permissions[0].actions == ["*/read"]

    custom_id = str(uuid.uuid4())
    custom = auth.role_definitions.create_or_update(RG, custom_id, {
        "role_name": "vault-writer", "assignable_scopes": [RG],
        "permissions": [{"actions": ["Microsoft.KeyVault/vaults/write"]}]})
    assert custom.role_type == "CustomRole"

    principal = oid(cred)
    name = str(uuid.uuid4())
    ra = auth.role_assignments.create(RG, name, {"role_definition_id": reader[0].id, "principal_id": principal})
    assert ra.scope == RG and ra.principal_id == principal and ra.id.endswith(name)
    assert auth.role_assignments.get(RG, name).role_definition_id == reader[0].id
    with pytest.raises(HttpResponseError) as e:
        auth.role_assignments.create(RG, str(uuid.uuid4()), {"role_definition_id": reader[0].id, "principal_id": principal})
    assert e.value.error.code == "RoleAssignmentExists"
    assert [a.name for a in auth.role_assignments.list_for_resource_group("rbac")] == [name]
    assert [a.name for a in auth.role_assignments.list_for_scope(RG, filter=f"principalId eq '{principal}'")] == [name]
    assert len(list(auth.role_assignments.list_for_subscription())) == 1

    auth.role_assignments.delete(RG, name)
    assert list(auth.role_assignments.list_for_resource_group("rbac")) == []
    auth.role_definitions.delete(RG, custom_id)


def test_rbac_evaluation_in_audit_mode(https, monkeypatch):
    http, url, bundle = https
    _, admin_auth, admin_res = clients(url, monkeypatch, bundle, "admin-app")
    admin_res.resource_groups.create_or_update("rbac", {"location": "eastus"})
    cred, _, res = clients(url, monkeypatch, bundle, "reader-app")
    reader = next(iter(admin_auth.role_definitions.list(RG, filter="roleName eq 'Reader'")))
    admin_auth.role_assignments.create(RG, str(uuid.uuid4()), {"role_definition_id": reader.id, "principal_id": oid(cred)})

    ids = []
    hook = lambda r: ids.append(r.http_response.headers["x-ms-request-id"])
    label = lambda rid: requests.get(f"{http}/_mcle/iam/explain", params={"request_id": rid}).json()["outcome"]
    res.resources.begin_create_or_update(
        "rbac", "Microsoft.KeyVault", "", "vaults", "kv1", api_version="2023-07-01",
        parameters={"location": "eastus", "properties": {}}, raw_response_hook=hook).result()
    denied = label(ids[0])
    assert denied["label"] == "would-deny" and "Microsoft.KeyVault/vaults/write" in denied["decision"]["reason"]
    requests.post(f"{http}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        with pytest.raises(HttpResponseError) as e:
            res.resources.begin_create_or_update(
                "rbac", "Microsoft.KeyVault", "", "vaults", "kv2", api_version="2023-07-01",
                parameters={"location": "eastus", "properties": {}}).result()
    finally:
        requests.post(f"{http}/_mcle/iam/mode", json={"mode": "audit"})
    assert e.value.status_code == 403 and e.value.error.code == "AuthorizationFailed"
    assert f"The client '{oid(cred)}' with object id '{oid(cred)}' does not have authorization to perform action 'Microsoft.KeyVault/vaults/write' over scope '" in e.value.error.message
    ids.clear()
    res.resources.get("rbac", "Microsoft.KeyVault", "", "vaults", "kv1", api_version="2023-07-01", raw_response_hook=hook)
    assert label(ids[0])["label"] == "allow"
