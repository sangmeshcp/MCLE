# verifies(L2): azure/authorization: DenyAssignments_Create, DenyAssignments_Delete, DenyAssignments_Get, DenyAssignments_List, DenyAssignments_ListForResourceGroup, DenyAssignments_ListForResource, DenyAssignments_ListForScope
import base64
import json
import urllib.request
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
RG = f"/subscriptions/{SUB}/resourceGroups/limits"
BLOB_READ = "Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read"


def oid(cred):
    body = cred.get_token(ARM).token.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(body + "=" * (-len(body) % 4)))["oid"]


@pytest.fixture(scope="module")
def https(tmp_path_factory):
    for url in start():
        bundle = tmp_path_factory.mktemp("ca") / "ca.pem"
        bundle.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        yield url, url.replace("http://", "https://"), str(bundle)


def clients(https_url, monkeypatch, bundle, app):
    monkeypatch.setenv("REQUESTS_CA_BUNDLE", bundle)
    cred = ClientSecretCredential(TENANT, app, "secret", authority=https_url, disable_instance_discovery=True)
    kw = dict(base_url=https_url, credential_scopes=[ARM])
    return cred, AuthorizationManagementClient(cred, SUB, **kw), ResourceManagementClient(cred, SUB, **kw)


def put_deny(url, bundle, cred, scope, name, props):
    r = requests.put(f"{url}{scope}/providers/Microsoft.Authorization/denyAssignments/{name}",
                     params={"api-version": "2022-04-01"}, json={"properties": props}, verify=bundle,
                     headers={"Authorization": f"Bearer {cred.get_token(ARM).token}"})
    assert r.status_code == 201, r.text
    return r.json()


def role(auth, name):
    return next(iter(auth.role_definitions.list(RG, filter=f"roleName eq '{name}'")))


def enforce(http, on):
    requests.post(f"{http}/_mcle/iam/mode", json={"mode": "enforce" if on else "audit"})


def create_vault(res, name):
    return res.resources.begin_create_or_update(
        "limits", "Microsoft.KeyVault", "", "vaults", name, api_version="2023-07-01",
        parameters={"location": "eastus", "properties": {}}).result()


def test_deny_assignments(https, monkeypatch):
    http, url, bundle = https
    admin, auth, admin_res = clients(url, monkeypatch, bundle, "admin-app")
    admin_res.resource_groups.create_or_update("limits", {"location": "eastus"})
    user, _, res = clients(url, monkeypatch, bundle, "deny-app")
    owner = role(auth, "Owner")
    auth.role_assignments.create(f"/subscriptions/{SUB}", str(uuid.uuid4()), {"role_definition_id": owner.id, "principal_id": oid(admin)})
    auth.role_assignments.create(RG, str(uuid.uuid4()), {"role_definition_id": role(auth, "Contributor").id, "principal_id": oid(user)})

    name = str(uuid.uuid4())
    doc = put_deny(url, bundle, admin, RG, name, {
        "denyAssignmentName": "no-vault-writes",
        "permissions": [{"actions": ["Microsoft.KeyVault/vaults/write"]}],
        "principals": [{"id": "00000000-0000-0000-0000-000000000000", "type": "SystemDefined"}],
        "excludePrincipals": [{"id": oid(admin), "type": "ServicePrincipal"}],
    })
    assert doc["id"] == f"{RG}/providers/Microsoft.Authorization/denyAssignments/{name}"
    got = auth.deny_assignments.get(RG, name)
    assert got.deny_assignment_name == "no-vault-writes" and got.scope == RG
    assert got.permissions[0].actions == ["Microsoft.KeyVault/vaults/write"] and got.is_system_protected is False
    assert [d.name for d in auth.deny_assignments.list_for_resource_group("limits")] == [name]
    assert [d.name for d in auth.deny_assignments.list()] == [name]
    assert [d.name for d in auth.deny_assignments.list_for_scope(RG, filter="denyAssignmentName eq 'no-vault-writes'")] == [name]
    assert list(auth.deny_assignments.list_for_scope(RG, filter="denyAssignmentName eq 'other'")) == []
    assert [d.name for d in auth.deny_assignments.list_for_resource(
        "limits", "Microsoft.KeyVault", "", "vaults", "kv")] == [name]

    enforce(http, True)
    try:
        with pytest.raises(HttpResponseError) as e:
            create_vault(res, "kv-denied")
        create_vault(admin_res, "kv-admin")
    finally:
        enforce(http, False)
    assert e.value.status_code == 403 and e.value.error.code == "DenyAssignmentAuthorizationFailed"
    assert f"because of the deny assignment with name 'no-vault-writes' and Id '{name}' at scope '{RG}'" in e.value.error.message

    requests.delete(f"{url}{RG}/providers/Microsoft.Authorization/denyAssignments/{name}",
                    params={"api-version": "2022-04-01"}, verify=bundle,
                    headers={"Authorization": f"Bearer {admin.get_token(ARM).token}"}).raise_for_status()
    assert list(auth.deny_assignments.list_for_resource_group("limits")) == []
    with pytest.raises(HttpResponseError) as e:
        auth.deny_assignments.get(RG, name)
    assert e.value.status_code == 404
    enforce(http, True)
    try:
        create_vault(res, "kv-allowed")
    finally:
        enforce(http, False)


def test_abac_conditions_on_blob_reads(https, monkeypatch):
    http, url, bundle = https
    admin, auth, admin_res = clients(url, monkeypatch, bundle, "admin-app")
    admin_res.resource_groups.create_or_update("limits", {"location": "eastus"})
    acct = f"{RG}/providers/Microsoft.Storage/storageAccounts/abacacct"
    for path, body in [(acct, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}),
                       (f"{acct}/blobServices/default/containers/logs", {"properties": {}}),
                       (f"{acct}/blobServices/default/containers/secret", {"properties": {}})]:
        admin_res.resources.begin_create_or_update_by_id(resource_id=path, api_version="2023-05-01", parameters=body).result()
    user, _, _ = clients(url, monkeypatch, bundle, "abac-app")
    auth.role_assignments.create(acct, str(uuid.uuid4()), {
        "role_definition_id": role(auth, "Storage Blob Data Reader").id, "principal_id": oid(user),
        "condition_version": "2.0",
        "condition": f"((!(ActionMatches{{'{BLOB_READ}'}})) OR (@Resource[Microsoft.Storage/storageAccounts/blobServices/containers:name] StringEquals 'logs'))",
    })
    auth.role_assignments.create(acct, str(uuid.uuid4()), {"role_definition_id": role(auth, "Storage Blob Data Contributor").id, "principal_id": oid(admin)})
    blob = lambda c: f"http://abacacct.blob.core.windows.net/{c}/2024/a.txt"
    hdr = lambda cred: {"Authorization": f"Bearer {cred.get_token('https://storage.azure.com/.default').token}",
                        "x-ms-version": "2025-11-05"}
    proxies = {"http": http}
    for c in ["logs", "secret"]:
        r = requests.put(blob(c), data=b"hi", proxies=proxies,
                         headers={**hdr(admin), "x-ms-blob-type": "BlockBlob"})
        assert r.status_code == 201, r.text

    enforce(http, True)
    try:
        ok = requests.get(blob("logs"), headers=hdr(user), proxies=proxies)
        denied = requests.get(blob("secret"), headers=hdr(user), proxies=proxies)
        write = requests.put(blob("logs"), data=b"x", proxies=proxies,
                             headers={**hdr(user), "x-ms-blob-type": "BlockBlob"})
    finally:
        enforce(http, False)
    assert ok.status_code == 200 and ok.content == b"hi"
    assert denied.status_code == 403 and denied.headers["x-ms-error-code"] == "AuthorizationPermissionMismatch"
    assert "<Code>AuthorizationPermissionMismatch</Code>" in denied.text
    assert write.status_code == 403
    rid = denied.headers["x-ms-request-id"]
    reason = requests.get(f"{http}/_mcle/iam/explain", params={"request_id": rid}).json()["outcome"]["decision"]["reason"]
    assert f"{BLOB_READ} at {acct}/blobServices/default/containers/secret/blobs/2024/a.txt" in reason
