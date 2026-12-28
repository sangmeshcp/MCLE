# verifies(L2): azure/cosmosdb: SqlResources_CreateUpdateSqlStoredProcedure, SqlResources_GetSqlStoredProcedure, SqlResources_DeleteSqlStoredProcedure, SqlResources_ListSqlStoredProcedures, SqlResources_CreateUpdateSqlTrigger, SqlResources_GetSqlTrigger, SqlResources_DeleteSqlTrigger, SqlResources_ListSqlTriggers, SqlResources_CreateUpdateSqlUserDefinedFunction, SqlResources_GetSqlUserDefinedFunction, SqlResources_DeleteSqlUserDefinedFunction, SqlResources_ListSqlUserDefinedFunctions, MongoDBResources_CreateUpdateMongoDBDatabase, MongoDBResources_GetMongoDBDatabase, MongoDBResources_DeleteMongoDBDatabase, MongoDBResources_ListMongoDBDatabases, MongoDBResources_CreateUpdateMongoDBCollection, MongoDBResources_GetMongoDBCollection, MongoDBResources_DeleteMongoDBCollection, MongoDBResources_ListMongoDBCollections, GremlinResources_CreateUpdateGremlinDatabase, GremlinResources_GetGremlinDatabase, GremlinResources_DeleteGremlinDatabase, GremlinResources_ListGremlinDatabases, GremlinResources_CreateUpdateGremlinGraph, GremlinResources_GetGremlinGraph, GremlinResources_DeleteGremlinGraph, GremlinResources_ListGremlinGraphs, CassandraResources_CreateUpdateCassandraKeyspace, CassandraResources_GetCassandraKeyspace, CassandraResources_DeleteCassandraKeyspace, CassandraResources_ListCassandraKeyspaces, CassandraResources_CreateUpdateCassandraTable, CassandraResources_GetCassandraTable, CassandraResources_DeleteCassandraTable, CassandraResources_ListCassandraTables, TableResources_CreateUpdateTable, TableResources_GetTable, TableResources_DeleteTable, TableResources_ListTables, SqlResources_GetSqlDatabaseThroughput, SqlResources_UpdateSqlDatabaseThroughput, SqlResources_MigrateSqlDatabaseToAutoscale, SqlResources_MigrateSqlDatabaseToManualThroughput, SqlResources_GetSqlContainerThroughput, SqlResources_UpdateSqlContainerThroughput, SqlResources_MigrateSqlContainerToAutoscale, SqlResources_MigrateSqlContainerToManualThroughput, MongoDBResources_GetMongoDBDatabaseThroughput, MongoDBResources_UpdateMongoDBDatabaseThroughput, MongoDBResources_MigrateMongoDBDatabaseToAutoscale, MongoDBResources_MigrateMongoDBDatabaseToManualThroughput, MongoDBResources_GetMongoDBCollectionThroughput, MongoDBResources_UpdateMongoDBCollectionThroughput, MongoDBResources_MigrateMongoDBCollectionToAutoscale, MongoDBResources_MigrateMongoDBCollectionToManualThroughput, TableResources_GetTableThroughput, TableResources_UpdateTableThroughput, TableResources_MigrateTableToAutoscale, TableResources_MigrateTableToManualThroughput, CassandraResources_GetCassandraKeyspaceThroughput, CassandraResources_UpdateCassandraKeyspaceThroughput, CassandraResources_MigrateCassandraKeyspaceToAutoscale, CassandraResources_MigrateCassandraKeyspaceToManualThroughput, CassandraResources_GetCassandraTableThroughput, CassandraResources_UpdateCassandraTableThroughput, CassandraResources_MigrateCassandraTableToAutoscale, CassandraResources_MigrateCassandraTableToManualThroughput, GremlinResources_GetGremlinDatabaseThroughput, GremlinResources_UpdateGremlinDatabaseThroughput, GremlinResources_MigrateGremlinDatabaseToAutoscale, GremlinResources_MigrateGremlinDatabaseToManualThroughput, GremlinResources_GetGremlinGraphThroughput, GremlinResources_UpdateGremlinGraphThroughput, GremlinResources_MigrateGremlinGraphToAutoscale, GremlinResources_MigrateGremlinGraphToManualThroughput
import base64
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.cosmosdb import CosmosDBManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def account(mcle):
    client = CosmosDBManagementClient(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"cos{uuid.uuid4().hex[:12]}"
    client.database_accounts.begin_create_or_update(rg, name, {
        "location": "eastus", "database_account_offer_type": "Standard",
        "locations": [{"location_name": "eastus"}]}).result()
    return client, rg, name


def body(name, options=None, **extra):
    properties = {"resource": {"id": name, **extra}}
    if options:
        properties["options"] = options
    return {"properties": properties}


# One row per API: operations, the database-level name, then the container-level name.
APIS = [
    ("mongo_db_resources", "mongo_db_database", "mongo_db_collection", {}),
    ("gremlin_resources", "gremlin_database", "gremlin_graph", {"partitionKey": {"paths": ["/pk"]}}),
    ("cassandra_resources", "cassandra_keyspace", "cassandra_table",
     {"schema": {"columns": [{"name": "id", "type": "uuid"}], "partitionKeys": [{"name": "id"}]}}),
    ("sql_resources", "sql_database", "sql_container", {"partitionKey": {"paths": ["/pk"]}}),
]


def plural(name):
    return "mongo_db_" + name.split("_")[-1] + "s" if name.startswith("mongo") else name + "s"


@pytest.mark.parametrize("group,database,container,extra", APIS)
def test_databases_containers_and_throughput(account, group, database, container, extra):
    client, rg, name = account
    ops = getattr(client, group)
    db = (rg, name, "db1")
    made = getattr(ops, f"begin_create_update_{database}")(
        *db, body("db1", {"throughput": 400})).result()
    assert made.resource.id == "db1"
    assert [d.name for d in getattr(ops, f"list_{plural(database)}")(rg, name)] == ["db1"]
    child = (*db, "c1")
    getattr(ops, f"begin_create_update_{container}")(*child, body("c1", **extra)).result()
    assert getattr(ops, f"get_{container}")(*child).resource.id == "c1"
    assert [c.name for c in getattr(ops, f"list_{plural(container)}")(*db)] == ["c1"]

    assert getattr(ops, f"get_{database}_throughput")(*db).resource.throughput == 400
    with pytest.raises(ResourceNotFoundError):
        getattr(ops, f"get_{container}_throughput")(*child)
    update = getattr(ops, f"begin_update_{database}_throughput")
    assert update(*db, {"properties": {"resource": {"throughput": 500}}}).result().resource.throughput == 500
    with pytest.raises(HttpResponseError) as e:
        update(*db, {"properties": {"resource": {"throughput": 450}}}).result()
    assert e.value.status_code == 400
    scaled = getattr(ops, f"begin_migrate_{database}_to_autoscale")(*db).result()
    assert scaled.resource.autoscale_settings.max_throughput == 1000
    manual = getattr(ops, f"begin_migrate_{database}_to_manual_throughput")(*db).result()
    assert manual.resource.throughput == 1000 and manual.resource.autoscale_settings is None

    other = (rg, name, "db2")
    getattr(ops, f"begin_create_update_{database}")(*other, body("db2")).result()
    getattr(ops, f"begin_create_update_{container}")(
        *other, "c2", body("c2", {"autoscaleSettings": {"maxThroughput": 4000}}, **extra)).result()
    second = (*other, "c2")
    assert getattr(ops, f"get_{container}_throughput")(*second).resource.autoscale_settings.max_throughput == 4000
    getattr(ops, f"begin_migrate_{container}_to_manual_throughput")(*second).result()
    getattr(ops, f"begin_migrate_{container}_to_autoscale")(*second).result()
    getattr(ops, f"begin_update_{container}_throughput")(*second, {"properties": {"resource": {"throughput": 600}}}).result()

    getattr(ops, f"begin_delete_{container}")(*child).result()
    getattr(ops, f"begin_delete_{database}")(*db).result()
    with pytest.raises(ResourceNotFoundError):
        getattr(ops, f"get_{database}")(*db)


def test_tables(account):
    client, rg, name = account
    tables = client.table_resources
    at = (rg, name, "t1")
    tables.begin_create_update_table(*at, body("t1", {"throughput": 400})).result()
    assert tables.get_table(*at).resource.id == "t1"
    assert [t.name for t in tables.list_tables(rg, name)] == ["t1"]
    assert tables.get_table_throughput(*at).resource.throughput == 400
    tables.begin_update_table_throughput(*at, {"properties": {"resource": {"throughput": 500}}}).result()
    tables.begin_migrate_table_to_autoscale(*at).result()
    tables.begin_migrate_table_to_manual_throughput(*at).result()
    tables.begin_delete_table(*at).result()
    with pytest.raises(ResourceNotFoundError):
        tables.get_table(*at)


def test_server_side_scripts(account):
    client, rg, name = account
    sql = client.sql_resources
    sql.begin_create_update_sql_database(rg, name, "db", body("db")).result()
    sql.begin_create_update_sql_container(
        rg, name, "db", "c", body("c", partitionKey={"paths": ["/pk"]})).result()
    at = (rg, name, "db", "c")
    for kind, extra in [("sql_stored_procedure", {}), ("sql_trigger", {}), ("sql_user_defined_function", {})]:
        getattr(sql, f"begin_create_update_{kind}")(*at, "s", body("s", body="function () {}", **extra)).result()
        assert getattr(sql, f"get_{kind}")(*at, "s").resource.body == "function () {}"
        assert [x.name for x in getattr(sql, f"list_{kind}s")(*at)] == ["s"]
        getattr(sql, f"begin_delete_{kind}")(*at, "s").result()
        with pytest.raises(ResourceNotFoundError):
            getattr(sql, f"get_{kind}")(*at, "s")
