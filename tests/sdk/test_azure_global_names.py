# verifies(L2): azure/storage: StorageAccounts_CheckNameAvailability, StorageAccounts_Create
"""A name Azure keeps unique worldwide cannot be taken twice, in another resource group or
subscription, and checkNameAvailability says the same. Each sandbox has its own names."""
import uuid

import pytest
import requests

SUBS = ["00000000-0000-0000-0000-000000000000", "11111111-1111-1111-1111-111111111111"]
TENANT = str(uuid.UUID(int=1))
VAULT = {"tenantId": TENANT, "accessPolicies": [], "sku": {"family": "A", "name": "standard"}}


def at(sub, group, kind, name):
    return f"/subscriptions/{sub}/resourceGroups/{group}/providers/{kind}/{name}"


@pytest.fixture
def arm(mcle):
    def new(sandbox_id=None):
        sb = sandbox_id or f"n-{uuid.uuid4().hex[:12]}"
        requests.post(f"{mcle}/_mcle/sandboxes", json={"id": sb}).raise_for_status()

        def call(method, path, api="2023-01-01", body=None):
            return requests.request(method, f"{mcle}{path}?api-version={api}", json=body, headers={
                "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0.", "x-mcle-sandbox": sb})
        for sub in SUBS:
            for group in ("one", "two"):
                call("PUT", f"/subscriptions/{sub}/resourceGroups/{group}", body={"location": "eastus"})
        return call
    return new


# type, api version, body, status, code
KINDS = [
    ("Microsoft.Storage/storageAccounts", "2023-01-01",
     {"sku": {"name": "Standard_LRS"}, "kind": "StorageV2"}, 409, "StorageAccountAlreadyTaken"),
    ("Microsoft.KeyVault/vaults", "2023-07-01", {"properties": VAULT}, 409, "VaultAlreadyExists"),
    ("Microsoft.DocumentDB/databaseAccounts", "2024-05-15",
     {"properties": {"databaseAccountOfferType": "Standard", "locations": [{"locationName": "eastus"}]}},
     400, "BadRequest"),
    ("Microsoft.AppConfiguration/configurationStores", "2023-03-01", {"sku": {"name": "standard"}},
     409, "NameUnavailable"),
    ("Microsoft.ServiceBus/namespaces", "2022-10-01-preview", {}, 409, "Conflict"),
    ("Microsoft.EventHub/namespaces", "2024-01-01", {}, 409, "Conflict"),
    ("Microsoft.Sql/servers", "2021-11-01",
     {"properties": {"administratorLogin": "a", "administratorLoginPassword": "Passw0rd!Passw0rd"}},
     409, "NameAlreadyExists"),
    ("Microsoft.DBforPostgreSQL/flexibleServers", "2022-12-01", {"properties": {}},
     409, "ServerNameAlreadyExists"),
    ("Microsoft.Cache/redis", "2023-08-01",
     {"properties": {"sku": {"name": "Basic", "family": "C", "capacity": 0}}}, 409, "NameNotAvailable"),
    ("Microsoft.Web/sites", "2023-01-01", {}, 409, "Conflict"),
    ("Microsoft.ApiManagement/service", "2022-08-01",
     {"sku": {"name": "Developer", "capacity": 1},
      "properties": {"publisherEmail": "a@example.com", "publisherName": "a"}}, 409, "ServiceAlreadyExists"),
]


@pytest.mark.parametrize("kind,api,body,status,code", KINDS, ids=[k[0].split(".")[1] for k in KINDS])
def test_a_global_name_is_taken_once(arm, kind, api, body, status, code):
    call = arm()
    name = f"taken{uuid.uuid4().hex[:8]}"
    body = {"location": "eastus", **body}
    first = at(SUBS[0], "one", kind, name)
    # Storage accounts are lower case only.
    shouted = name if "Storage" in kind else name.upper()
    assert call("PUT", first, api, body).status_code in (200, 201, 202)
    for sub, group, wanted in [(SUBS[0], "two", name), (SUBS[1], "one", shouted)]:
        r = call("PUT", at(sub, group, kind, wanted), api, body)
        assert (r.status_code, r.json()["error"]["code"]) == (status, code), r.text
        assert call("GET", at(sub, group, kind, wanted), api).status_code == 404
    # The holder can still be written, however its id is cased.
    assert call("PUT", at(SUBS[0], "ONE", kind, shouted), api, body).status_code in (200, 201, 202)
    assert arm()("PUT", first, api, body).status_code in (200, 201, 202), "another sandbox"
    assert call("DELETE", first, api).status_code in (200, 202, 204)


@pytest.mark.parametrize("a,b", [("Microsoft.ServiceBus/namespaces", "Microsoft.EventHub/namespaces")])
def test_namespaces_share_a_domain(arm, a, b):
    call = arm()
    body = {"location": "eastus"}
    assert call("PUT", at(SUBS[0], "one", a, "shared-ns"), "2022-10-01-preview", body).ok
    assert call("PUT", at(SUBS[0], "two", b, "shared-ns"), "2024-01-01", body).status_code == 409


def test_a_soft_deleted_vault_keeps_its_name(arm):
    call = arm()
    body = {"location": "eastus", "properties": VAULT}
    first = at(SUBS[0], "one", "Microsoft.KeyVault/vaults", "kept-vault")
    assert call("PUT", first, "2023-07-01", body).ok
    assert call("DELETE", first, "2023-07-01").ok
    r = call("PUT", at(SUBS[1], "one", "Microsoft.KeyVault/vaults", "kept-vault"), "2023-07-01", body)
    assert (r.status_code, r.json()["error"]["code"]) == (409, "VaultAlreadyExists"), r.text
    r = call("POST", f"/subscriptions/{SUBS[1]}/providers/Microsoft.KeyVault/checkNameAvailability",
             "2023-07-01", {"name": "kept-vault", "type": "Microsoft.KeyVault/vaults"})
    assert r.json()["nameAvailable"] is False


def test_custom_subdomains_are_global(arm):
    call = arm()
    kind, api = "Microsoft.CognitiveServices/accounts", "2023-05-01"

    def account(sub, name, domain):
        props = {"customSubDomainName": domain} if domain else {}
        return call("PUT", at(sub, "one", kind, name), api,
                    {"location": "eastus", "kind": "OpenAI", "sku": {"name": "S0"}, "properties": props})
    assert account(SUBS[0], "ai", "mine").ok
    # The account name itself is the resource group's to choose.
    assert account(SUBS[1], "ai", None).ok
    r = account(SUBS[1], "other", "MINE")
    assert (r.status_code, r.json()["error"]["code"]) == (400, "CustomDomainInUse"), r.text
    r = call("PATCH", at(SUBS[1], "one", kind, "ai"), api, {"properties": {"customSubDomainName": "mine"}})
    assert (r.status_code, r.json()["error"]["code"]) == (400, "CustomDomainInUse"), r.text


CHECKS = [
    ("Microsoft.Storage/storageAccounts", "Microsoft.Storage/checkNameAvailability", "2023-01-01"),
    ("Microsoft.KeyVault/vaults", "Microsoft.KeyVault/checkNameAvailability", "2023-07-01"),
    ("Microsoft.AppConfiguration/configurationStores",
     "Microsoft.AppConfiguration/checkNameAvailability", "2023-03-01"),
    ("Microsoft.Web/sites", "Microsoft.Web/checkNameAvailability", "2023-01-01"),
]


@pytest.mark.parametrize("kind,check,api", CHECKS, ids=[c[0].split(".")[1] for c in CHECKS])
def test_check_name_availability_agrees(arm, kind, check, api):
    call = arm()
    body = {"location": "eastus", "properties": VAULT if "KeyVault" in kind else {}}

    def free(name):
        r = call("POST", f"/subscriptions/{SUBS[1]}/providers/{check}", api, {"name": name, "type": kind})
        assert r.ok, r.text
        return r.json()["nameAvailable"]
    assert free("askedabout")
    # Created through the generic resources API, or typed: either takes the name.
    assert call("PUT", at(SUBS[0], "one", kind, "askedabout"), api, body).ok
    assert not free("askedabout")


def test_a_cosmos_name_does_not_take_a_storage_name(arm):
    call = arm()
    assert call("PUT", at(SUBS[0], "one", "Microsoft.DocumentDB/databaseAccounts", "bothkinds"), "2024-05-15",
                {"location": "eastus", "properties": {"databaseAccountOfferType": "Standard", "locations": []}}).ok
    r = call("POST", f"/subscriptions/{SUBS[0]}/providers/Microsoft.Storage/checkNameAvailability",
             "2023-01-01", {"name": "bothkinds", "type": "Microsoft.Storage/storageAccounts"})
    assert r.json()["nameAvailable"] is True
    assert call("HEAD", "/providers/Microsoft.DocumentDB/databaseAccountNames/BothKinds", "2024-05-15").status_code == 200
