# verifies(L2): azure/tables: Table_Create, Table_Query, Table_Delete
# verifies(L2): azure/tables: Table_InsertEntity, Table_QueryEntityWithPartitionAndRowKey, Table_QueryEntities, Table_UpdateEntity, Table_MergeEntity, Table_DeleteEntity
# verifies(L1): azure/tables: Service_GetStatistics
# verifies(L2): azure/tables: Table_GetAccessPolicy, Table_SetAccessPolicy, Service_GetProperties, Service_SetProperties
import base64
import json
import urllib.request
import uuid
from datetime import datetime, timezone

import pytest
from azure.core import MatchConditions
from azure.core.credentials import AzureNamedKeyCredential
from azure.core.exceptions import HttpResponseError, ResourceExistsError, ResourceModifiedError, ResourceNotFoundError
from azure.data.tables import (EdmType, EntityProperty, TableAccessPolicy, TableAnalyticsLogging, TableCorsRule,
                               TableServiceClient, TableTransactionError, UpdateMode)

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-tables{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode(), method="PUT",
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    urllib.request.urlopen(req).read()


@pytest.fixture
def svc(mcle):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    _arm(mcle, "/providers/Microsoft.Storage/storageAccounts/tablesacct1?api-version=2023-05-01",
         {"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}})
    return TableServiceClient("http://tablesacct1.table.core.windows.net",
                              credential=AzureNamedKeyCredential("tablesacct1", KEY), proxies={"http": mcle})


def test_tables(svc):
    name = "t" + uuid.uuid4().hex[:10]
    svc.create_table(name)
    with pytest.raises(ResourceExistsError):
        svc.create_table(name)
    svc.create_table(name + "b")
    assert name in [t.name for t in svc.list_tables()]
    assert [t.name for t in svc.query_tables(f"TableName eq '{name}b'")] == [name + "b"]
    svc.delete_table(name + "b")
    assert name + "b" not in [t.name for t in svc.list_tables()]
    t = svc.create_table_if_not_exists(name)
    assert t.table_name == name
    with pytest.raises(ValueError):
        svc.create_table("1bad")
    svc.set_service_properties(analytics_logging=TableAnalyticsLogging(read=True))
    assert svc.get_service_properties()["analytics_logging"].read is True
    svc.set_service_properties(cors=[TableCorsRule(["*"], ["GET"])])
    got = svc.get_service_properties()
    assert got["cors"][0].allowed_methods == ["GET"] and got["analytics_logging"].read is True
    svc.get_service_stats()
    t.set_table_access_policy({"reader": TableAccessPolicy(permission="r", expiry=datetime(2027, 1, 1))})
    assert t.get_table_access_policy()["reader"].permission == "r"
    with pytest.raises((HttpResponseError, ValueError)):
        t.set_table_access_policy({f"p{i}": None for i in range(6)})
    svc.delete_table(name)
    assert svc.create_table(name).get_table_access_policy() == {}


def test_entities(svc):
    t = svc.create_table("ents" + uuid.uuid4().hex[:8])
    now = datetime(2024, 5, 1, 12, 0, tzinfo=timezone.utc)
    meta = t.create_entity({"PartitionKey": "p1", "RowKey": "r1", "Name": "Ada", "Age": 36,
                            "Big": EntityProperty(2**40, EdmType.INT64), "When": now,
                            "Id": uuid.UUID(int=7), "Raw": b"\x00\x01", "Score": 1.5, "On": True})
    with pytest.raises(ResourceExistsError):
        t.create_entity({"PartitionKey": "p1", "RowKey": "r1"})
    e = t.get_entity("p1", "r1")
    assert e["Name"] == "Ada" and e["Age"] == 36 and e["Big"].value == 2**40 and e["When"] == now
    assert e["Id"] == uuid.UUID(int=7) and e["Raw"] == b"\x00\x01" and e["Score"] == 1.5 and e["On"] is True
    assert e.metadata["etag"] == meta["etag"]
    sel = t.get_entity("p1", "r1", select=["Name"])
    assert "Name" in sel and "Age" not in sel

    t.update_entity({"PartitionKey": "p1", "RowKey": "r1", "Age": 37}, mode=UpdateMode.MERGE)
    e2 = t.get_entity("p1", "r1")
    assert e2["Age"] == 37 and e2["Name"] == "Ada" and e2.metadata["etag"] != meta["etag"]
    with pytest.raises(ResourceModifiedError):
        t.update_entity({"PartitionKey": "p1", "RowKey": "r1", "Age": 1}, mode=UpdateMode.REPLACE,
                        etag=meta["etag"], match_condition=MatchConditions.IfNotModified)
    t.update_entity({"PartitionKey": "p1", "RowKey": "r1", "Only": "x"}, mode=UpdateMode.REPLACE)
    assert set(k for k in t.get_entity("p1", "r1")) == {"PartitionKey", "RowKey", "Only"}
    with pytest.raises(ResourceNotFoundError):
        t.update_entity({"PartitionKey": "p1", "RowKey": "nope", "A": 1})
    t.upsert_entity({"PartitionKey": "p1", "RowKey": "r2", "A": 1}, mode=UpdateMode.MERGE)
    t.upsert_entity({"PartitionKey": "p1", "RowKey": "r2", "B": 2}, mode=UpdateMode.MERGE)
    assert t.get_entity("p1", "r2")["A"] == 1

    t.delete_entity("p1", "r2")
    with pytest.raises(ResourceNotFoundError):
        t.get_entity("p1", "r2")
    t.delete_entity("p1", "r2")


def test_queries(svc):
    t = svc.create_table("q" + uuid.uuid4().hex[:8])
    for p in ("a", "b"):
        for i in range(5):
            t.create_entity({"PartitionKey": p, "RowKey": f"{i:03}", "N": i, "Tag": "even" if i % 2 == 0 else "odd"})
    rows = list(t.query_entities("PartitionKey eq @p and N ge @n", parameters={"p": "b", "n": 3}))
    assert [(r["PartitionKey"], r["RowKey"]) for r in rows] == [("b", "003"), ("b", "004")]
    assert len(list(t.query_entities("Tag eq 'even' or N eq 1"))) == 8
    assert len(list(t.query_entities("not (Tag eq 'even')"))) == 4
    pages = list(t.list_entities(results_per_page=3).by_page())
    assert [len(list(p)) for p in pages] == [3, 3, 3, 1]
    assert [r["RowKey"] for r in t.list_entities(select=["RowKey"])][:2] == ["000", "001"]
    with pytest.raises(ResourceNotFoundError):
        list(svc.get_table_client("missingtable").list_entities())


def test_transactions(svc):
    t = svc.create_table("tx" + uuid.uuid4().hex[:8])
    t.create_entity({"PartitionKey": "p", "RowKey": "keep", "V": 0})
    t.create_entity({"PartitionKey": "p", "RowKey": "gone", "V": 0})
    t.submit_transaction([
        ("create", {"PartitionKey": "p", "RowKey": "new", "V": 1}),
        ("update", {"PartitionKey": "p", "RowKey": "keep", "V": 2}, {"mode": UpdateMode.MERGE}),
        ("upsert", {"PartitionKey": "p", "RowKey": "up", "V": 3}),
        ("delete", {"PartitionKey": "p", "RowKey": "gone"}),
    ])
    assert sorted(r["RowKey"] for r in t.list_entities()) == ["keep", "new", "up"]
    assert t.get_entity("p", "keep")["V"] == 2
    with pytest.raises(TableTransactionError) as err:
        t.submit_transaction([
            ("create", {"PartitionKey": "p", "RowKey": "other", "V": 1}),
            ("create", {"PartitionKey": "p", "RowKey": "new", "V": 1}),
        ])
    assert err.value.error_code == "EntityAlreadyExists" and err.value.index == 1
    with pytest.raises(ResourceNotFoundError):
        t.get_entity("p", "other")
