# verifies(L2): azure/cosmosdb: DatabaseAccounts_CreateOrUpdate, DatabaseAccounts_Get, DatabaseAccounts_Update, DatabaseAccounts_Delete, DatabaseAccounts_List, DatabaseAccounts_ListByResourceGroup, DatabaseAccounts_CheckNameExists
# verifies(L2): azure/cosmosdb: DatabaseAccounts_ListKeys, DatabaseAccounts_ListReadOnlyKeys, DatabaseAccounts_GetReadOnlyKeys, DatabaseAccounts_ListConnectionStrings, DatabaseAccounts_RegenerateKey
# verifies(L2): azure/cosmosdb: SqlResources_CreateUpdateSqlDatabase, SqlResources_GetSqlDatabase, SqlResources_DeleteSqlDatabase, SqlResources_ListSqlDatabases
# verifies(L2): azure/cosmosdb: SqlResources_CreateUpdateSqlContainer, SqlResources_GetSqlContainer, SqlResources_DeleteSqlContainer, SqlResources_ListSqlContainers
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.cosmosdb import CosmosDBManagementClient
from azure.mgmt.cosmosdb.models import (
    ContainerPartitionKey,
    DatabaseAccountCreateUpdateParameters,
    DatabaseAccountRegenerateKeyParameters,
    DatabaseAccountUpdateParameters,
    Location,
    SqlContainerCreateUpdateParameters,
    SqlContainerResource,
    SqlDatabaseCreateUpdateParameters,
    SqlDatabaseResource,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-cosmos"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def cosmos(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return CosmosDBManagementClient(_UnusedCredential(), SUB, **kw)


def _account(cosmos, name):
    params = DatabaseAccountCreateUpdateParameters(
        location="eastus", locations=[Location(location_name="eastus", failover_priority=0)], tags={"env": "t"}
    )
    return cosmos.database_accounts.begin_create_or_update(RG, name, params).result()


def test_account_lifecycle(cosmos):
    acct = _account(cosmos, "acct1")
    assert acct.name == "acct1" and acct.provisioning_state == "Succeeded"
    assert cosmos.database_accounts.get(RG, "acct1").tags == {"env": "t"}
    cosmos.database_accounts.begin_update(RG, "acct1", DatabaseAccountUpdateParameters(tags={"env": "u"})).result()
    assert cosmos.database_accounts.get(RG, "acct1").tags == {"env": "u"}
    assert "acct1" in [a.name for a in cosmos.database_accounts.list_by_resource_group(RG)]
    assert "acct1" in [a.name for a in cosmos.database_accounts.list()]
    assert cosmos.database_accounts.check_name_exists("acct1") is True
    assert cosmos.database_accounts.check_name_exists("nonexistent-acct") is False

    keys = cosmos.database_accounts.list_keys(RG, "acct1")
    assert keys.primary_master_key and keys.secondary_master_key
    ro = cosmos.database_accounts.list_read_only_keys(RG, "acct1")
    assert ro.primary_readonly_master_key
    assert cosmos.database_accounts.get_read_only_keys(RG, "acct1").secondary_readonly_master_key
    conns = cosmos.database_accounts.list_connection_strings(RG, "acct1")
    assert conns.connection_strings
    cosmos.database_accounts.begin_regenerate_key(RG, "acct1", DatabaseAccountRegenerateKeyParameters(key_kind="primary")).result()
    assert cosmos.database_accounts.list_keys(RG, "acct1").primary_master_key != keys.primary_master_key

    cosmos.database_accounts.begin_delete(RG, "acct1").result()
    with pytest.raises(ResourceNotFoundError):
        cosmos.database_accounts.get(RG, "acct1")


def test_sql_databases_and_containers(cosmos):
    _account(cosmos, "acct2")
    sql = cosmos.sql_resources
    sql.begin_create_update_sql_database(RG, "acct2", "db1", SqlDatabaseCreateUpdateParameters(resource=SqlDatabaseResource(id="db1"), options={})).result()
    assert sql.get_sql_database(RG, "acct2", "db1").resource.id == "db1"
    assert "db1" in [d.name for d in sql.list_sql_databases(RG, "acct2")]

    pk = ContainerPartitionKey(paths=["/pk"], kind="Hash")
    params = SqlContainerCreateUpdateParameters(resource=SqlContainerResource(id="c1", partition_key=pk), options={})
    sql.begin_create_update_sql_container(RG, "acct2", "db1", "c1", params).result()
    assert sql.get_sql_container(RG, "acct2", "db1", "c1").resource.partition_key.paths == ["/pk"]
    assert "c1" in [c.name for c in sql.list_sql_containers(RG, "acct2", "db1")]
    sql.begin_delete_sql_container(RG, "acct2", "db1", "c1").result()
    with pytest.raises(ResourceNotFoundError):
        sql.get_sql_container(RG, "acct2", "db1", "c1")
    sql.begin_delete_sql_database(RG, "acct2", "db1").result()
    with pytest.raises(ResourceNotFoundError):
        sql.get_sql_database(RG, "acct2", "db1")
