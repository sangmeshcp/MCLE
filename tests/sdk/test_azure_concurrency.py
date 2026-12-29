# verifies(L2): azure/keyvaultdata: CreateKey, GetKeyVersions
# verifies(L2): azure/keyvault: Vaults_CreateOrUpdate, Vaults_UpdateAccessPolicy, Vaults_Get
# verifies(L2): azure/storage: StorageAccounts_Create, StorageAccounts_Update, StorageAccounts_GetProperties
# verifies(L2): azure/appconfiguration: ConfigurationStores_Create, ConfigurationStores_Update, ConfigurationStores_Get
"""Clients change the parts of one resource at the same time; none of the changes may be lost."""
import time
import urllib.request
import uuid
from concurrent.futures import ThreadPoolExecutor

import pytest
from azure.core.credentials import AccessToken
from azure.keyvault.keys import KeyClient
from azure.mgmt.appconfiguration import AppConfigurationManagementClient
from azure.mgmt.appconfiguration import models as appconfig
from azure.mgmt.keyvault import KeyVaultManagementClient
from azure.mgmt.keyvault import models as vaults
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.mgmt.storage import models as storage

from conftest import start
from test_azure_dns import SUB, _Bearer, _UnusedCredential

N = 16
ROUNDS = 10
TENANT = "00000000-0000-0000-0000-000000000000"


@pytest.fixture(scope="module")
def mcle():
    # An emulator of its own: what these tests leave behind would show in others' listings.
    yield from start()


@pytest.fixture(scope="module")
def mcle_https(mcle, tmp_path_factory):
    bundle = tmp_path_factory.mktemp("ca") / "bundle.pem"
    bundle.write_bytes(urllib.request.urlopen(f"{mcle}/_mcle/ca.pem").read())
    return mcle.replace("http://", "https://"), str(bundle)


class _Token:
    def get_token(self, *args, **kwargs):
        return AccessToken("e30.eyJvaWQiOiJ0ZXN0In0.", int(time.time()) + 3600)

    def get_token_info(self, *args, **kwargs):
        return self.get_token()


def at_once(change, items):
    with ThreadPoolExecutor(N) as pool:
        return list(pool.map(change, items))


def mgmt(cls, mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        "race", {"location": "eastus"})
    return cls(_UnusedCredential(), SUB, **kw)


def name(prefix):
    return prefix + uuid.uuid4().hex[:10]


def test_key_versions_made_at_once(mcle_https):
    url, bundle = mcle_https
    keys = KeyClient(url, _Token(), connection_verify=bundle, verify_challenge_resource=False)
    for _ in range(ROUNDS):
        key = name("k")
        made = at_once(lambda _: keys.create_ec_key(key).properties.version, range(N))
        assert set(made) == {p.version for p in keys.list_properties_of_key_versions(key)}


def test_access_policies_added_at_once(mcle):
    client = mgmt(KeyVaultManagementClient, mcle)
    for _ in range(ROUNDS):
        vault = name("kv")
        client.vaults.begin_create_or_update("race", vault, vaults.VaultCreateOrUpdateParameters(
            location="eastus", properties=vaults.VaultProperties(
                tenant_id=TENANT, sku=vaults.Sku(family="A", name="standard"), access_policies=[]))).result()

        def add(object_id):
            entry = vaults.AccessPolicyEntry(tenant_id=TENANT, object_id=object_id,
                                             permissions=vaults.Permissions(secrets=["get"]))
            client.vaults.update_access_policy("race", vault, "add", vaults.VaultAccessPolicyParameters(
                properties=vaults.VaultAccessPolicyProperties(access_policies=[entry])))

        ids = [str(uuid.uuid4()) for _ in range(N)]
        at_once(add, ids)
        kept = client.vaults.get("race", vault).properties.access_policies
        assert set(ids) - {p.object_id for p in kept} == set()


def test_storage_account_properties_set_at_once(mcle):
    client = mgmt(StorageManagementClient, mcle)
    update = storage.StorageAccountUpdateParameters
    for _ in range(ROUNDS):
        account = name("st")
        client.storage_accounts.begin_create("race", account, storage.StorageAccountCreateParameters(
            location="eastus", sku=storage.Sku(name="Standard_LRS"), kind="StorageV2")).result()
        changes = [update(access_tier="Cool"), update(enable_https_traffic_only=False), update(tags={"a": "b"}),
                   update(allow_blob_public_access=False), update(minimum_tls_version="TLS1_2"),
                   update(identity=storage.Identity(type="SystemAssigned")), update(public_network_access="Disabled")]
        at_once(lambda c: client.storage_accounts.update("race", account, c), changes)
        got = client.storage_accounts.get_properties("race", account)
        assert (got.access_tier, got.enable_https_traffic_only, got.tags, got.public_network_access,
                got.identity is not None) == ("Cool", False, {"a": "b"}, "Disabled", True)


def test_configuration_store_properties_set_at_once(mcle):
    client = mgmt(AppConfigurationManagementClient, mcle)
    update = appconfig.ConfigurationStoreUpdateParameters
    for _ in range(ROUNDS):
        store = name("cf")
        client.configuration_stores.begin_create("race", store, appconfig.ConfigurationStore(
            location="eastus", sku=appconfig.Sku(name="standard"))).result()
        changes = [update(tags={"a": "b"}), update(disable_local_auth=True), update(public_network_access="Disabled"),
                   update(identity=appconfig.ResourceIdentity(type="SystemAssigned")),
                   update(sku=appconfig.Sku(name="premium"))]
        at_once(lambda c: client.configuration_stores.begin_update("race", store, c).result(), changes)
        got = client.configuration_stores.get("race", store)
        assert (got.tags, got.disable_local_auth, got.public_network_access, got.identity is not None,
                got.sku.name) == ({"a": "b"}, True, "Disabled", True, "premium")
