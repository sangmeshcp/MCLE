# verifies(L2): gcp/datastore: projects.lookup, projects.commit, projects.allocateIds, projects.reserveIds, projects.beginTransaction, projects.rollback
# verifies(L2): gcp/datastore: projects.runQuery, projects.runAggregationQuery
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud.datastore_v1.services.datastore import DatastoreClient
from google.cloud.datastore_v1.types import (
    AggregationQuery, CommitRequest, CompositeFilter, Entity, Filter, Key, Mutation, PartitionId, PropertyFilter,
    PropertyOrder, PropertyReference, Query, Value, KindExpression, Projection)


@pytest.fixture
def ds(mcle):
    return DatastoreClient(transport="rest", credentials=AnonymousCredentials(),
                           client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def _key(project, *path, ns=""):
    els = []
    for i in range(0, len(path), 2):
        kind, ident = path[i], path[i + 1] if i + 1 < len(path) else None
        e = Key.PathElement(kind=kind)
        if isinstance(ident, int):
            e.id = ident
        elif ident:
            e.name = ident
        els.append(e)
    return Key(partition_id=PartitionId(project_id=project, namespace_id=ns), path=els)


def _v(x):
    if isinstance(x, bool):
        return Value(boolean_value=x)
    if isinstance(x, int):
        return Value(integer_value=x)
    if isinstance(x, float):
        return Value(double_value=x)
    if isinstance(x, list):
        return Value(array_value={"values": [_v(e) for e in x]})
    return Value(string_value=x)


def _ent(key, **props):
    return Entity(key=key, properties={k: _v(v) for k, v in props.items()})


def _commit(ds, project, *mutations, tx=None):
    req = {"project_id": project, "mutations": list(mutations),
           "mode": CommitRequest.Mode.TRANSACTIONAL if tx else CommitRequest.Mode.NON_TRANSACTIONAL}
    if tx:
        req["transaction"] = tx
    return ds.commit(request=req)


def test_entities(ds, project):
    k = _key(project, "Task", "t1")
    res = _commit(ds, project, Mutation(insert=_ent(k, done=False, n=1)),
                  Mutation(insert=_ent(_key(project, "Task"), n=2)))
    auto = res.mutation_results[1].key
    assert auto.path[0].id > 0 and not res.mutation_results[0].key.path
    with pytest.raises(ex.Conflict):
        _commit(ds, project, Mutation(insert=_ent(k)))
    with pytest.raises(ex.NotFound):
        _commit(ds, project, Mutation(update=_ent(_key(project, "Task", "nope"))))

    got = ds.lookup(request={"project_id": project, "keys": [k, auto, _key(project, "Task", "nope")]})
    assert len(got.found) == 2 and len(got.missing) == 1
    v1 = next(f for f in got.found if f.entity.key.path[0].name == "t1").version

    upd = _commit(ds, project, Mutation(update=_ent(k, done=True, n=1)))
    assert upd.mutation_results[0].version > v1
    stale = _commit(ds, project, Mutation(upsert=_ent(k, done=False), base_version=v1))
    assert stale.mutation_results[0].conflict_detected
    assert ds.lookup(request={"project_id": project, "keys": [k]}).found[0].entity.properties["done"].boolean_value

    # A failing mutation leaves the whole commit unapplied.
    with pytest.raises(ex.Conflict):
        _commit(ds, project, Mutation(upsert=_ent(_key(project, "Task", "t9"))), Mutation(insert=_ent(k)))
    assert not ds.lookup(request={"project_id": project, "keys": [_key(project, "Task", "t9")]}).found

    tx = ds.begin_transaction(request={"project_id": project}).transaction
    assert tx
    _commit(ds, project, Mutation(delete=auto), tx=tx)
    assert not ds.lookup(request={"project_id": project, "keys": [auto]}).found
    ds.rollback(request={"project_id": project, "transaction": ds.begin_transaction(request={"project_id": project}).transaction})

    ids = ds.allocate_ids(request={"project_id": project, "keys": [_key(project, "Task"), _key(project, "Task")]})
    assert len({x.path[0].id for x in ids.keys}) == 2
    ds.reserve_ids(request={"project_id": project, "keys": [_key(project, "Task", 42)]})

    # Namespaces are separate.
    _commit(ds, project, Mutation(insert=_ent(_key(project, "Task", "t1", ns="other"))))
    assert ds.lookup(request={"project_id": project, "keys": [_key(project, "Task", "t1", ns="other")]}).found


def _pf(name, op, value):
    return Filter(property_filter=PropertyFilter(property=PropertyReference(name=name), op=op, value=value))


def test_queries(ds, project):
    cities = ["Oslo", "Rome", "Lima"]
    muts = [Mutation(insert=_ent(_key(project, "Item", f"i{i}"), n=i, city=cities[i % 3], tags=[f"t{i % 2}"]))
            for i in range(9)]
    muts.append(Mutation(insert=_ent(_key(project, "Item", "i0", "Item", "child"), n=100, city="Oslo", tags=[])))
    _commit(ds, project, *muts)

    def run(q):
        return ds.run_query(request={"project_id": project, "query": q}).batch

    b = run(Query(kind=[KindExpression(name="Item")],
                  filter=_pf("n", PropertyFilter.Operator.GREATER_THAN_OR_EQUAL, _v(4)),
                  order=[PropertyOrder(property=PropertyReference(name="n"),
                                       direction=PropertyOrder.Direction.DESCENDING)],
                  limit=3))
    assert [r.entity.properties["n"].integer_value for r in b.entity_results] == [100, 8, 7]
    assert b.more_results == b.MoreResultsType.MORE_RESULTS_AFTER_LIMIT
    nxt = run(Query(kind=[KindExpression(name="Item")],
                    filter=_pf("n", PropertyFilter.Operator.GREATER_THAN_OR_EQUAL, _v(4)),
                    order=[PropertyOrder(property=PropertyReference(name="n"),
                                         direction=PropertyOrder.Direction.DESCENDING)],
                    start_cursor=b.end_cursor, limit=3))
    assert [r.entity.properties["n"].integer_value for r in nxt.entity_results] == [6, 5, 4]

    b = run(Query(kind=[KindExpression(name="Item")], filter=Filter(composite_filter=CompositeFilter(
        op=CompositeFilter.Operator.AND, filters=[
            _pf("city", PropertyFilter.Operator.IN, _v(["Oslo", "Lima"])),
            _pf("tags", PropertyFilter.Operator.EQUAL, _v("t0")),
        ])), projection=[Projection(property=PropertyReference(name="n"))]))
    assert sorted(r.entity.properties["n"].integer_value for r in b.entity_results) == [0, 2, 6, 8]
    assert b.entity_result_type == b.entity_result_type.PROJECTION

    anc = run(Query(kind=[KindExpression(name="Item")],
                    filter=_pf("__key__", PropertyFilter.Operator.HAS_ANCESTOR,
                               Value(key_value=_key(project, "Item", "i0")))))
    assert [r.entity.key.path[-1].name for r in anc.entity_results] == ["i0", "child"]

    keys = run(Query(kind=[KindExpression(name="Item")], projection=[Projection(property=PropertyReference(name="__key__"))],
                     offset=8))
    assert keys.skipped_results == 8 and len(keys.entity_results) == 2
    assert run(Query(kind=[KindExpression(name="None")])).entity_results == []

    agg = ds.run_aggregation_query(request={"project_id": project, "aggregation_query": AggregationQuery(
        nested_query=Query(kind=[KindExpression(name="Item")],
                           filter=_pf("n", PropertyFilter.Operator.LESS_THAN, _v(100))),
        aggregations=[
            AggregationQuery.Aggregation(alias="c", count={}),
            AggregationQuery.Aggregation(alias="s", sum={"property": {"name": "n"}}),
            AggregationQuery.Aggregation(alias="a", avg={"property": {"name": "n"}}),
        ])})
    p = agg.batch.aggregation_results[0].aggregate_properties
    assert p["c"].integer_value == 9 and p["s"].integer_value == 36 and p["a"].double_value == 4.0
