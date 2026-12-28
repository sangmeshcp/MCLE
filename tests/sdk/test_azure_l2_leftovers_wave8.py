# verifies(L2): azure/arm: Providers_Get, Providers_Register, Subscriptions_Get, Subscriptions_List
# verifies(L2): azure/appconfiguration: ConfigurationStores_GetDeleted, ConfigurationStores_PurgeDeleted
# verifies(L2): azure/sql: ReplicationLinks_Get, ReplicationLinks_ListByDatabase
# verifies(L2): azure/queue: Service_GetStatistics
# verifies(L2): azure/tables: Service_GetStatistics
# verifies(L2): azure/storage: StorageAccounts_GetCustomerInitiatedMigration
import base64
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.data.tables import TableServiceClient
from azure.mgmt.appconfiguration import AppConfigurationManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.sql import SqlManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.storage.queue import QueueServiceClient

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def _client(kind, mcle, *args):
    return kind(_Unused(), *args, base_url=mcle, authentication_policy=_Bearer())


def _account(mcle, name):
    rg = f"rg{uuid.uuid4().hex[:8]}"
    storage = _client(StorageManagementClient, mcle, SUB)
    storage.storage_accounts.begin_create(
        rg, name, {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_RAGRS"}}).result()
    return storage, rg


def test_providers(mcle):
    resources = _client(ResourceManagementClient, mcle, SUB)
    provider = resources.providers.get("Microsoft.Storage")
    assert provider.namespace == "Microsoft.Storage"
    assert resources.providers.register("Microsoft.Storage").registration_state in ("Registered", "Registering")


def test_subscriptions(mcle):
    # azure-mgmt-resource 25 moved the subscription client to a package the tests do not install.
    subscriptions = pytest.importorskip("azure.mgmt.resource.subscriptions")
    client = _client(subscriptions.SubscriptionClient, mcle)
    listed = [s.subscription_id for s in client.subscriptions.list()]
    assert listed
    assert client.subscriptions.get(listed[0]).subscription_id == listed[0]


def test_deleted_app_configuration_stores(mcle):
    config = _client(AppConfigurationManagementClient, mcle, SUB)
    stores = config.configuration_stores
    with pytest.raises(ResourceNotFoundError):
        stores.get_deleted("eastus", "never-made")
    stores.begin_purge_deleted("eastus", "never-made").result()


def test_replication_links(mcle):
    sql = _client(SqlManagementClient, mcle, SUB)
    rg, server = f"rg{uuid.uuid4().hex[:8]}", f"sql{uuid.uuid4().hex[:8]}"
    sql.servers.begin_create_or_update(rg, server, {
        "location": "eastus", "administrator_login": "admin1", "administrator_login_password": "Passw0rd!x"}).result()
    sql.databases.begin_create_or_update(rg, server, "db", {"location": "eastus"}).result()
    assert list(sql.replication_links.list_by_database(rg, server, "db")) == []
    with pytest.raises(ResourceNotFoundError):
        sql.replication_links.get(rg, server, "db", str(uuid.uuid4()))


def test_queue_and_table_statistics(mcle):
    _account(mcle, "statsacct")
    credential = {"account_name": "statsacct", "account_key": KEY}
    queues = QueueServiceClient("http://statsacct.queue.core.windows.net", credential=credential,
                                proxies={"http": mcle})
    assert queues.get_service_stats()["geo_replication"]["status"] == "live"
    from azure.core.credentials import AzureNamedKeyCredential
    tables = TableServiceClient("http://statsacct.table.core.windows.net",
                                credential=AzureNamedKeyCredential("statsacct", KEY), proxies={"http": mcle})
    assert tables.get_service_stats()["geo_replication"]["status"] == "live"


def test_customer_initiated_migration(mcle):
    storage, rg = _account(mcle, f"st{uuid.uuid4().hex[:12]}")
    if not hasattr(storage.storage_accounts, "get_customer_initiated_migration"):
        pytest.skip("this azure-mgmt-storage has no customer-initiated migration")
    account = next(iter(storage.storage_accounts.list_by_resource_group(rg))).name
    got = storage.storage_accounts.get_customer_initiated_migration(rg, account, "default")
    assert got.name == "default" and got.target_sku_name == "Standard_RAGRS"
