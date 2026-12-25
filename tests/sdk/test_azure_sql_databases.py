# verifies(L2): azure/sql: Databases_CreateOrUpdate, Databases_Get, Databases_Update, Databases_Delete, Databases_ListByServer
"""SQL databases through the management SDK."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.sql import SqlManagementClient
from azure.mgmt.sql.models import Database

from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential


def test_databases(mcle):
    run = uuid.uuid4().hex[:8]
    group, server = f"rg-sql-{run}", f"srv-{run}"
    arm = ResourceManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    arm.resource_groups.create_or_update(group, {"location": "eastus"})
    client = SqlManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())
    with pytest.raises(ResourceNotFoundError):
        client.databases.begin_create_or_update(group, server, "app", {"location": "eastus"}).result()
    client.servers.begin_create_or_update(group, server, {
        "location": "eastus", "administrator_login": "boss", "administrator_login_password": "Passw0rd!x"}).result()

    made = client.databases.begin_create_or_update(
        group, server, "app", {"location": "eastus", "sku": {"name": "S0"}, "tags": {"a": "1"}}).result()
    assert made.status == "Online" and made.current_service_objective_name == "S0" and made.database_id
    again = client.databases.begin_create_or_update(
        group, server, "app",
        # Terraform sends an empty pool id for a database outside any pool.
        Database(location="eastus", sku={"name": "S1"}, elastic_pool_id="")).result()
    assert again.database_id == made.database_id and again.creation_date == made.creation_date
    assert client.databases.get(group, server, "APP").current_service_objective_name == "S1"
    changed = client.databases.begin_update(group, server, "app", {"tags": {"b": "2"}}).result()
    assert changed.tags["b"] == "2" and changed.sku.name == "S1"
    assert "app" in [d.name for d in client.databases.list_by_server(group, server)]

    for unsupported in (Database(location="eastus", create_mode="Copy", source_database_id=made.id),
                        Database(location="eastus", elastic_pool_id=f"/subscriptions/{SUB}/elasticPools/p")):
        with pytest.raises(HttpResponseError) as err:
            client.databases.begin_create_or_update(group, server, "copy", unsupported).result()
        assert err.value.status_code == 400
    with pytest.raises(ResourceNotFoundError):
        client.databases.get(group, server, "copy")

    client.databases.begin_delete(group, server, "app").result()
    with pytest.raises(ResourceNotFoundError):
        client.databases.get(group, server, "app")
    assert "app" not in [d.name for d in client.databases.list_by_server(group, server)]
