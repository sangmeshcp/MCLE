"""Roles on the Blob and Key Vault certificate data planes, with access checks enforced."""
import requests

from test_azure_rbac import SUB, clients
from test_azure_rbac_resources import ROLES, Enforced, https, principal, status  # noqa: F401

ROLES.update({"Blob Data Owner": "b7e6dc6d-f1e8-4753-8033-0f276bb0955b",
              "Blob Data Reader": "2a2b9908-6ea1-4ae2-8e65-a410df84e7d1",
              "Blob Data Contributor": "ba92f5b4-2d11-453d-a403-e96b0029c9fe",
              "Key Vault Administrator": "00482a5a-887f-4fb3-b363-3b7fe8e74483"})
RG = f"/subscriptions/{SUB}/resourceGroups/scoped"


def test_blob_data_roles(https, monkeypatch):
    http, url, bundle = https
    acct = f"{RG}/providers/Microsoft.Storage/storageAccounts/wave8acct"
    _, _, resources = clients(url, monkeypatch, bundle, "admin-app")
    resources.resource_groups.create_or_update("scoped", {"location": "eastus"})
    for path, body in [(acct, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}),
                       (f"{acct}/blobServices/default/containers/data", {"properties": {}})]:
        resources.resources.begin_create_or_update_by_id(
            resource_id=path, api_version="2023-05-01", parameters=body).result()
    reader, _ = principal(https, monkeypatch, acct, "Blob Data Reader")
    writer, _ = principal(https, monkeypatch, acct, "Blob Data Contributor")
    owner, _ = principal(https, monkeypatch, acct, "Blob Data Owner")

    def call(cred, method, path, headers=None, data=None):
        token = cred.get_token("https://storage.azure.com/.default").token
        return requests.request(method, f"http://wave8acct.blob.core.windows.net{path}", data=data,
                                proxies={"http": http},
                                headers={"Authorization": f"Bearer {token}", "x-ms-version": "2025-11-05",
                                         **(headers or {})})

    for name in ("a", "b"):
        assert call(writer, "PUT", f"/data/{name}", {"x-ms-blob-type": "BlockBlob"}, b"x").status_code == 201
    part = ("--b\r\nContent-Type: application/http\r\nContent-ID: {i}\r\n\r\n"
            "DELETE /data/{name} HTTP/1.1\r\nAuthorization: {auth}\r\n\r\n")

    def batch(cred):
        auth = f"Bearer {cred.get_token('https://storage.azure.com/.default').token}"
        body = "".join(part.format(i=i, name=n, auth=auth) for i, n in enumerate(("a", "b"))) + "--b--"
        return call(cred, "POST", "/?comp=batch", {"Content-Type": "multipart/mixed; boundary=b"}, body)

    with Enforced(http):
        assert call(reader, "GET", "/?comp=list").status_code == 200
        lease = {"x-ms-lease-action": "acquire", "x-ms-lease-duration": "-1"}
        assert call(reader, "PUT", "/data/a?comp=lease", lease).status_code == 403
        assert call(reader, "PUT", "/data/a?comp=snapshot").status_code == 403
        assert call(reader, "GET", "/data/a?comp=tags").status_code == 403
        # Microsoft gives tags to the owner role only.
        assert call(writer, "GET", "/data/a?comp=tags").status_code == 403
        assert call(owner, "GET", "/data/a?comp=tags").status_code == 200
        # Each request of a batch is authorized on its own.
        refused = batch(reader)
        assert refused.status_code == 202 and refused.text.count("HTTP/1.1 403") == 2
        allowed = batch(writer)
        assert allowed.status_code == 202 and allowed.text.count("HTTP/1.1 202") == 2


def test_certificate_roles(https, monkeypatch):
    http, url, bundle = https
    vault = f"{RG}/providers/Microsoft.KeyVault/vaults/wave8kv"
    _, _, resources = clients(url, monkeypatch, bundle, "admin-app")
    resources.resource_groups.create_or_update("scoped", {"location": "eastus"})
    resources.resources.begin_create_or_update(
        "scoped", "Microsoft.KeyVault", "", "vaults", "wave8kv", api_version="2023-07-01",
        parameters={"location": "eastus", "properties": {
            "tenantId": "00000000-0000-0000-0000-000000000001", "accessPolicies": [],
            "sku": {"family": "A", "name": "standard"}}}).result()
    admin, _ = principal(https, monkeypatch, vault, "Key Vault Administrator")
    user, _ = principal(https, monkeypatch, vault, "Key Vault Secrets User")
    host = "wave8kv.vault.azure.net"
    with Enforced(http):
        assert status(https, admin, host, "/certificates?api-version=7.4") == 200
        assert status(https, user, host, "/certificates?api-version=7.4") == 403
