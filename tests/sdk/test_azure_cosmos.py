# verifies(L2): azure/cosmosdata: GetDatabaseAccount, CreateDatabase, ListDatabases, GetDatabase, DeleteDatabase
# verifies(L2): azure/cosmosdata: CreateCollection, ListCollections, GetCollection, ReplaceCollection, DeleteCollection, ListPartitionKeyRanges
# verifies(L2): azure/cosmosdata: CreateDocument, ListDocuments, GetDocument, ReplaceDocument, PatchDocument, DeleteDocument
import base64
import json
import urllib.request
import uuid

import pytest
from azure.core import MatchConditions
from azure.cosmos import CosmosClient, PartitionKey, exceptions

SUB = "00000000-0000-0000-0000-000000000000"
KEY = base64.b64encode(b"emulator-account-key").decode()


def _arm(mcle, path, body, method="PUT"):
    url = f"{mcle}/subscriptions/{SUB}/resourceGroups/rg-cosmos{path}"
    req = urllib.request.Request(url, data=json.dumps(body).encode() if body is not None else None, method=method,
                                 headers={"Content-Type": "application/json",
                                          "Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."})
    return json.loads(urllib.request.urlopen(req).read() or b"null")


ACCT = "/providers/Microsoft.DocumentDB/databaseAccounts/cosmosacct1"


@pytest.fixture
def client(mcle):
    _arm(mcle, "?api-version=2021-04-01", {"location": "eastus"})
    _arm(mcle, f"{ACCT}?api-version=2024-08-15",
         {"location": "eastus", "kind": "GlobalDocumentDB",
          "properties": {"databaseAccountOfferType": "Standard", "locations": [{"locationName": "eastus"}]}})
    return CosmosClient("http://cosmosacct1.documents.azure.com:80/", credential=KEY, proxies={"http": mcle},
                        connection_timeout=10)


def test_databases_and_containers(client, mcle):
    name = "db" + uuid.uuid4().hex[:8]
    db = client.create_database(name)
    with pytest.raises(exceptions.CosmosResourceExistsError):
        client.create_database(name)
    assert name in [d["id"] for d in client.list_databases()]
    assert [d["id"] for d in client.query_databases(query="SELECT * FROM r WHERE r.id = @n",
                                                    parameters=[{"name": "@n", "value": name}])] == [name]
    c = db.create_container("orders", partition_key=PartitionKey(path="/customer"), default_ttl=-1)
    assert c.read()["partitionKey"]["paths"] == ["/customer"]
    assert ["orders"] == [x["id"] for x in db.list_containers()]
    db.replace_container(c, partition_key=PartitionKey(path="/customer"), default_ttl=3600)
    assert c.read()["defaultTtl"] == 3600
    db.create_container_if_not_exists("orders", partition_key=PartitionKey(path="/customer"))

    # Containers created through ARM are visible to the data plane, and the reverse.
    arm = _arm(mcle, f"{ACCT}/sqlDatabases/{name}/containers/orders?api-version=2024-08-15", None, "GET")
    assert arm["properties"]["resource"]["partitionKey"]["paths"] == ["/customer"]
    _arm(mcle, f"{ACCT}/sqlDatabases/{name}/containers/fromarm?api-version=2024-08-15",
         {"properties": {"resource": {"id": "fromarm", "partitionKey": {"paths": ["/k"], "kind": "Hash"}}}})
    db.get_container_client("fromarm").upsert_item({"id": "1", "k": "x"})

    db.delete_container("orders")
    with pytest.raises(exceptions.CosmosResourceNotFoundError):
        c.read()
    client.delete_database(name)
    with pytest.raises(exceptions.CosmosResourceNotFoundError):
        db.read()


@pytest.fixture
def container(client):
    db = client.create_database_if_not_exists("items" + uuid.uuid4().hex[:6])
    return db.create_container("c", partition_key=PartitionKey(path="/pk"))


def test_items(container):
    c = container
    created = c.create_item({"id": "1", "pk": "a", "n": 1, "tags": ["x"]})
    assert created["_etag"] and created["_ts"]
    with pytest.raises(exceptions.CosmosResourceExistsError):
        c.create_item({"id": "1", "pk": "a"})
    c.create_item({"id": "1", "pk": "b", "n": 9})
    assert c.read_item("1", partition_key="a")["n"] == 1
    replaced = c.replace_item("1", {"id": "1", "pk": "a", "n": 2})
    with pytest.raises(exceptions.CosmosAccessConditionFailedError):
        c.replace_item("1", {"id": "1", "pk": "a", "n": 3}, etag=created["_etag"],
                       match_condition=MatchConditions.IfNotModified)
    c.upsert_item({"id": "2", "pk": "a", "n": 5})
    c.upsert_item({"id": "2", "pk": "a", "n": 6, "tags": ["z"]})
    patched = c.patch_item("2", partition_key="a", patch_operations=[
        {"op": "incr", "path": "/n", "value": 4},
        {"op": "add", "path": "/extra", "value": {"k": True}},
        {"op": "set", "path": "/s", "value": "v"},
        {"op": "remove", "path": "/tags"},
    ])
    assert patched["n"] == 10 and patched["extra"] == {"k": True} and patched["s"] == "v" and "tags" not in patched
    with pytest.raises(exceptions.CosmosAccessConditionFailedError):
        c.patch_item("2", partition_key="a", patch_operations=[{"op": "set", "path": "/s", "value": "w"}],
                     filter_predicate="FROM c WHERE c.n > 100")
    assert len(list(c.read_all_items())) == 3
    c.delete_item("1", partition_key="b")
    with pytest.raises(exceptions.CosmosResourceNotFoundError):
        c.read_item("1", partition_key="b")
    with pytest.raises(exceptions.CosmosResourceNotFoundError):
        c.delete_item("1", partition_key="b")
    assert replaced["n"] == 2


def test_queries(container):
    c = container
    for i in range(12):
        c.create_item({"id": str(i), "pk": "even" if i % 2 == 0 else "odd", "n": i,
                       "city": ["Oslo", "Rome", "Lima"][i % 3], "tags": ["t%d" % (i % 4)]})
    rows = list(c.query_items("SELECT VALUE c.n FROM c WHERE c.n >= @m ORDER BY c.n DESC",
                              parameters=[{"name": "@m", "value": 8}], enable_cross_partition_query=True))
    assert rows == [11, 10, 9, 8]
    assert list(c.query_items("SELECT VALUE COUNT(1) FROM c", partition_key="odd")) == [6]
    grouped = list(c.query_items("SELECT c.city, COUNT(1) AS n FROM c GROUP BY c.city",
                                 enable_cross_partition_query=True))
    assert sorted((g["city"], g["n"]) for g in grouped) == [("Lima", 4), ("Oslo", 4), ("Rome", 4)]
    joined = list(c.query_items("SELECT c.id FROM c JOIN t IN c.tags WHERE t = 't1'",
                                enable_cross_partition_query=True))
    assert sorted(int(r["id"]) for r in joined) == [1, 5, 9]
    pages = list(c.query_items("SELECT * FROM c", enable_cross_partition_query=True, max_item_count=5).by_page())
    assert sum(len(list(p)) for p in pages) == 12 and len(pages) >= 3
    with pytest.raises(exceptions.CosmosHttpResponseError) as e:
        list(c.query_items("SELEC * FROM c", enable_cross_partition_query=True))
    assert e.value.status_code == 400


def test_transactional_batch(container):
    c = container
    c.create_item({"id": "keep", "pk": "p", "v": 0})
    c.create_item({"id": "gone", "pk": "p", "v": 0})
    results = c.execute_item_batch([
        ("create", ({"id": "new", "pk": "p", "v": 1},)),
        ("upsert", ({"id": "keep", "pk": "p", "v": 2},)),
        ("read", ("keep",)),
        ("delete", ("gone",)),
        ("patch", ("new", [{"op": "incr", "path": "/v", "value": 1}])),
    ], partition_key="p")
    assert [r["statusCode"] for r in results] == [201, 200, 200, 204, 200]
    assert c.read_item("new", partition_key="p")["v"] == 2
    with pytest.raises(exceptions.CosmosBatchOperationError) as e:
        c.execute_item_batch([
            ("create", ({"id": "other", "pk": "p"},)),
            ("create", ({"id": "new", "pk": "p"},)),
        ], partition_key="p")
    assert e.value.error_index == 1
    with pytest.raises(exceptions.CosmosResourceNotFoundError):
        c.read_item("other", partition_key="p")
