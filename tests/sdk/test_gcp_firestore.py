# verifies(L2): gcp/firestore: projects.databases.documents.get, projects.databases.documents.list, projects.databases.documents.listDocuments, projects.databases.documents.createDocument, projects.databases.documents.patch, projects.databases.documents.delete
# verifies(L2): gcp/firestore: projects.databases.documents.batchGet, projects.databases.documents.batchWrite, projects.databases.documents.beginTransaction, projects.databases.documents.commit, projects.databases.documents.rollback
# verifies(L2): gcp/firestore: projects.databases.documents.runQuery, projects.databases.documents.runAggregationQuery, projects.databases.documents.listCollectionIds
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud.firestore_v1.services.firestore import FirestoreClient
from google.cloud.firestore_v1.types import (
    Document, DocumentMask, Precondition, StructuredAggregationQuery, StructuredQuery, Value, Write,
    DocumentTransform)


@pytest.fixture
def fs(mcle):
    return FirestoreClient(transport="rest", credentials=AnonymousCredentials(),
                           client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def root():
    return f"projects/p{uuid.uuid4().hex[:8]}/databases/(default)/documents"


def _v(x):
    if isinstance(x, bool):
        return Value(boolean_value=x)
    if isinstance(x, int):
        return Value(integer_value=x)
    if isinstance(x, float):
        return Value(double_value=x)
    return Value(string_value=x)


def _doc(**kw):
    return Document(fields={k: _v(v) for k, v in kw.items()})


def test_documents(fs, root):
    # The REST binding of createDocument needs a parent document.
    team = f"{root}/teams/t1"
    d = fs.create_document(request={"parent": team, "collection_id": "users", "document_id": "ada", "document": _doc(name="Ada", age=36)})
    assert d.name == f"{team}/users/ada" and d.fields["age"].integer_value == 36
    with pytest.raises(ex.Conflict):
        fs.create_document(request={"parent": team, "collection_id": "users", "document_id": "ada", "document": _doc()})
    auto = fs.create_document(request={"parent": team, "collection_id": "users", "document": _doc(name="Bob", age=20)})
    assert len(auto.name.rsplit("/", 1)[1]) == 20

    got = fs.get_document(request={"name": d.name, "mask": DocumentMask(field_paths=["name"])})
    assert list(got.fields) == ["name"]
    with pytest.raises(ex.NotFound):
        fs.get_document(request={"name": f"{team}/users/nobody"})

    upd = fs.update_document(request={"document": Document(name=d.name, fields={"age": _v(37)}), "update_mask": DocumentMask(field_paths=["age"])})
    assert upd.fields["name"].string_value == "Ada" and upd.fields["age"].integer_value == 37
    assert upd.update_time > d.update_time and upd.create_time == d.create_time
    with pytest.raises(ex.BadRequest):
        fs.update_document(request={"document": Document(name=d.name, fields={}), "update_mask": DocumentMask(field_paths=["x"]), "current_document": Precondition(update_time=d.update_time)})
    with pytest.raises(ex.NotFound):
        fs.update_document(request={"document": Document(name=f"{team}/users/ghost", fields={}), "current_document": Precondition(exists=True)})

    fs.create_document(request={"parent": f"{team}/users/ada", "collection_id": "orders", "document_id": "o1", "document": _doc(total=5)})
    names = [x.name for x in fs.list_documents(request={"parent": team, "collection_id": "users", "page_size": 1})]
    assert len(names) == 2 and d.name in names
    assert list(fs.list_collection_ids(request={"parent": root})) == ["teams"]
    assert list(fs.list_collection_ids(request={"parent": d.name})) == ["orders"]

    fs.delete_document(request={"name": auto.name})
    with pytest.raises(ex.NotFound):
        fs.get_document(request={"name": auto.name})


def test_commit_and_batches(fs, root):
    db = root.rsplit("/documents", 1)[0]
    tx = fs.begin_transaction(request={"database": db}).transaction
    assert tx
    res = fs.commit(request={"database": db, "transaction": tx, "writes": [
        Write(update=Document(name=f"{root}/c/a", fields={"n": _v(1), "tags": Value(array_value={"values": [_v("x")]})})),
        Write(update=Document(name=f"{root}/c/b", fields={"n": _v(2)}), current_document=Precondition(exists=False)),
        Write(transform=DocumentTransform(document=f"{root}/c/a", field_transforms=[
            DocumentTransform.FieldTransform(field_path="n", increment=_v(4)),
            DocumentTransform.FieldTransform(field_path="tags", append_missing_elements={"values": [_v("x"), _v("y")]}),
            DocumentTransform.FieldTransform(field_path="at", set_to_server_value="REQUEST_TIME"),
        ])),
    ]})
    assert len(res.write_results) == 3 and res.write_results[2].transform_results[0].integer_value == 5
    a = fs.get_document(request={"name": f"{root}/c/a"})
    assert [v.string_value for v in a.fields["tags"].array_value.values] == ["x", "y"]
    assert a.fields["at"].timestamp_value == res.commit_time

    # A failed precondition rolls back the whole commit.
    with pytest.raises(ex.Conflict):
        fs.commit(request={"database": db, "writes": [
            Write(update=Document(name=f"{root}/c/z", fields={})),
            Write(update=Document(name=f"{root}/c/b", fields={}), current_document=Precondition(exists=False)),
        ]})
    fs.rollback(request={"database": db, "transaction": tx})

    found = list(fs.batch_get_documents(request={"database": db, "documents": [f"{root}/c/a", f"{root}/c/z"]}))
    assert [r.found.name for r in found if r.found.name] == [f"{root}/c/a"]
    assert [r.missing for r in found if r.missing] == [f"{root}/c/z"]

    bw = fs.batch_write(request={"database": db, "writes": [
        Write(update=Document(name=f"{root}/c/d", fields={"n": _v(4)})),
        Write(update=Document(name=f"{root}/c/a", fields={}), current_document=Precondition(exists=False)),
        Write(delete=f"{root}/c/b"),
    ]})
    assert [s.code for s in bw.status] == [0, 6, 0]


def test_queries(fs, root):
    base = f"{root}/shops/s1"
    cities = ["Oslo", "Rome", "Lima"]
    for i in range(9):
        fs.create_document(request={"parent": base, "collection_id": "items", "document_id": f"i{i}", "document": Document(fields={"n": _v(i), "city": _v(cities[i % 3]),
                                                     "tags": Value(array_value={"values": [_v(f"t{i % 2}")]})})})
    fs.create_document(request={"parent": f"{base}/items/i0", "collection_id": "items", "document_id": "nested", "document": _doc(n=100, city="Oslo")})

    def run(q, parent=base):
        return [r.document for r in fs.run_query(request={"parent": parent, "structured_query": q}) if r.document.name]

    F = StructuredQuery.FieldFilter
    q = StructuredQuery(
        from_=[StructuredQuery.CollectionSelector(collection_id="items")],
        where=StructuredQuery.Filter(field_filter=F(field=StructuredQuery.FieldReference(field_path="n"),
                                                    op=F.Operator.GREATER_THAN_OR_EQUAL, value=_v(4))),
        order_by=[StructuredQuery.Order(field=StructuredQuery.FieldReference(field_path="n"),
                                        direction=StructuredQuery.Direction.DESCENDING)],
        limit=3)
    assert [d.fields["n"].integer_value for d in run(q)] == [8, 7, 6]

    q = StructuredQuery(
        from_=[StructuredQuery.CollectionSelector(collection_id="items")],
        where=StructuredQuery.Filter(composite_filter=StructuredQuery.CompositeFilter(
            op=StructuredQuery.CompositeFilter.Operator.AND, filters=[
                StructuredQuery.Filter(field_filter=F(field=StructuredQuery.FieldReference(field_path="city"),
                                                      op=F.Operator.IN, value=Value(array_value={"values": [_v("Oslo"), _v("Lima")]}))),
                StructuredQuery.Filter(field_filter=F(field=StructuredQuery.FieldReference(field_path="tags"),
                                                      op=F.Operator.ARRAY_CONTAINS, value=_v("t0"))),
            ])),
        select=StructuredQuery.Projection(fields=[StructuredQuery.FieldReference(field_path="n")]))
    rows = run(q)
    assert [d.name.rsplit("/", 1)[1] for d in rows] == ["i0", "i2", "i6", "i8"]
    assert list(rows[0].fields) == ["n"]

    q = StructuredQuery(from_=[StructuredQuery.CollectionSelector(collection_id="items", all_descendants=True)],
                        order_by=[StructuredQuery.Order(field=StructuredQuery.FieldReference(field_path="n"))],
                        start_at={"values": [_v(7)], "before": True})
    assert [d.fields["n"].integer_value for d in run(q)] == [7, 8, 100]
    assert run(StructuredQuery(from_=[StructuredQuery.CollectionSelector(collection_id="none")])) == []

    agg = list(fs.run_aggregation_query(request={"parent": base, "structured_aggregation_query": StructuredAggregationQuery(
        structured_query=StructuredQuery(from_=[StructuredQuery.CollectionSelector(collection_id="items")]),
        aggregations=[
            StructuredAggregationQuery.Aggregation(alias="c", count={}),
            StructuredAggregationQuery.Aggregation(alias="s", sum={"field": {"field_path": "n"}}),
            StructuredAggregationQuery.Aggregation(alias="a", avg={"field": {"field_path": "n"}}),
        ])}))
    f = agg[0].result.aggregate_fields
    assert f["c"].integer_value == 9 and f["s"].integer_value == 36 and f["a"].double_value == 4.0
