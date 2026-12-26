"""Bigtable through google-cloud-bigtable.

Administration needs no engine. The data tests run against Google's emulator: a
`cbtemulator` binary named by MCLE_TEST_CBTEMULATOR, or a container when MCLE_TEST_SIDECARS
names a container CLI.
"""
import os
import socket
import subprocess
import time
import uuid

import grpc
import pytest
import requests
from google.api_core import exceptions
from google.cloud import bigtable, bigtable_admin_v2, bigtable_v2
from google.cloud.bigtable import column_family, row_filters
from google.cloud.bigtable_admin_v2.services.bigtable_instance_admin.transports import (
    BigtableInstanceAdminGrpcTransport,
)
from google.cloud.bigtable_admin_v2.services.bigtable_table_admin.transports import (
    BigtableTableAdminGrpcTransport,
)
from google.cloud.bigtable_v2.services.bigtable.transports import BigtableGrpcTransport

from conftest import start

# verifies(L2): gcp/bigtable: projects.instances.create, projects.instances.get, projects.instances.list
# verifies(L2): gcp/bigtable: projects.instances.delete, projects.instances.clusters.list, projects.instances.clusters.get
# verifies(L2): gcp/bigtable: projects.instances.tables.create, projects.instances.tables.get, projects.instances.tables.list
# verifies(L2): gcp/bigtable: projects.instances.tables.delete, projects.instances.tables.modifyColumnFamilies
# verifies(L2): gcp/bigtable: projects.instances.tables.dropRowRange, projects.instances.tables.readRows
# verifies(L2): gcp/bigtable: projects.instances.tables.sampleRowKeys, projects.instances.tables.mutateRow
# verifies(L2): gcp/bigtable: projects.instances.tables.mutateRows, projects.instances.tables.checkAndMutateRow
# verifies(L2): gcp/bigtable: projects.instances.tables.readModifyWriteRow

CBTEMULATOR = os.environ.get("MCLE_TEST_CBTEMULATOR")
SIDECARS = os.environ.get("MCLE_TEST_SIDECARS")
PROJECT = "mcle-project"


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


@pytest.fixture(scope="module")
def engine():
    """MCLE with a Bigtable engine behind it."""
    if CBTEMULATOR:
        port = free_port()
        proc = subprocess.Popen([CBTEMULATOR, "-host", "127.0.0.1", "-port", str(port)])
        try:
            deadline = time.time() + 20
            while True:
                try:
                    socket.create_connection(("127.0.0.1", port), 1).close()
                    break
                except OSError:
                    assert time.time() < deadline, "cbtemulator did not start"
                    time.sleep(0.05)
            yield from start({"MCLE_EXTERNAL_BIGTABLE_URL": f"http://127.0.0.1:{port}"})
        finally:
            proc.kill()
            proc.wait()
    elif SIDECARS:
        yield from start({"MCLE_SIDECARS": SIDECARS})
    else:
        pytest.skip("set MCLE_TEST_CBTEMULATOR or MCLE_TEST_SIDECARS to run data tests")


def client(url, monkeypatch):
    monkeypatch.setenv("BIGTABLE_EMULATOR_HOST", url.split("://")[1])
    return bigtable.Client(project=PROJECT, admin=True)


def new_instance(c):
    iid = "i-" + uuid.uuid4().hex[:10]
    instance = c.instance(iid, display_name="test")
    cluster = instance.cluster(iid + "-c1", location_id="us-central1-a", serve_nodes=1)
    instance.create(clusters=[cluster]).result(30)
    return instance


def test_admin_without_an_engine(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    assert instance.exists()
    instance.reload()
    assert instance.display_name == "test"
    assert instance.instance_id in [i.instance_id for i in c.list_instances()[0]]
    clusters = instance.list_clusters()[0]
    assert [cl.cluster_id for cl in clusters] == [instance.instance_id + "-c1"]
    assert instance.cluster(instance.instance_id + "-c1").exists()

    table = instance.table("t")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(2)})
    with pytest.raises(exceptions.AlreadyExists):
        table.create()
    assert [t.table_id for t in instance.list_tables()] == ["t"]
    table.column_family("cf2").create()
    assert sorted(table.list_column_families()) == ["cf", "cf2"]
    table.column_family("cf2").delete()
    assert list(table.list_column_families()) == ["cf"]

    # Data needs an engine, and says so.
    with pytest.raises(exceptions.MethodNotImplemented, match="--sidecars"):
        table.read_row(b"r")
    row = table.direct_row(b"r")
    row.set_cell("cf", b"q", b"v")
    # Older clients raise what newer ones return.
    try:
        assert row.commit().code == 12
    except exceptions.MethodNotImplemented:
        pass

    table.delete()
    assert not table.exists()
    instance.delete()
    assert not instance.exists()


def values(row, family="cf", column=b"q"):
    return [cell.value for cell in row.cells[family][column]]


def test_rows_through_the_engine(engine, monkeypatch):
    c = client(engine, monkeypatch)
    instance = new_instance(c)
    table = instance.table("events")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(5)})

    row = table.direct_row(b"a#1")
    row.set_cell("cf", b"q", b"one")
    row.commit()
    assert values(table.read_row(b"a#1")) == [b"one"]
    assert table.read_row(b"missing") is None

    rows = []
    for i in range(200):
        r = table.direct_row(f"b#{i:04d}".encode())
        r.set_cell("cf", b"q", os.urandom(16 * 1024))
        rows.append(r)
    assert all(s.code == 0 for s in table.mutate_rows(rows))
    # A response of several megabytes streams through in order.
    keys = [r.row_key for r in table.read_rows()]
    assert keys == sorted(keys) and len(keys) == 201
    assert len(list(table.read_rows(limit=3))) == 3
    assert list(table.sample_row_keys())

    cond = table.conditional_row(b"a#1", filter_=row_filters.ValueRegexFilter(b"one"))
    cond.set_cell("cf", b"q", b"two", state=True)
    assert cond.commit() is True
    assert values(table.read_row(b"a#1"))[0] == b"two"

    append = table.append_row(b"a#1")
    append.increment_cell_value("cf", b"n", 3)
    append.commit()
    got = table.read_row(b"a#1")
    assert values(got, column=b"n")[0] == (3).to_bytes(8, "big")

    table.drop_by_prefix(b"b#", timeout=30)
    assert [r.row_key for r in table.read_rows()] == [b"a#1"]
    table.truncate(timeout=30)
    assert list(table.read_rows()) == []

    # The engine's own errors reach the client, under the client's names.
    # The generated client, so that the client library does not retry the refusal.
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(
        channel=grpc.insecure_channel(engine.split("://")[1])))
    cell = {"family_name": "nope", "column_qualifier": b"q", "value": b"v"}
    with pytest.raises(exceptions.GoogleAPICallError, match="nope"):
        data.mutate_row(table_name=table.name, row_key=b"x", mutations=[{"set_cell": cell}],
                        retry=None)

    # Deleting and recreating a table starts empty.
    row = table.direct_row(b"kept")
    row.set_cell("cf", b"q", b"v")
    row.commit()
    table.delete()
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(1)})
    assert list(table.read_rows()) == []

    instance.delete()


def test_a_reset_drops_rows(engine, monkeypatch):
    c = client(engine, monkeypatch)
    instance = new_instance(c)
    table = instance.table("t")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(1)})
    row = table.direct_row(b"r")
    row.set_cell("cf", b"q", b"v")
    row.commit()
    requests.post(f"{engine}/_mcle/reset", timeout=10).raise_for_status()
    with pytest.raises(exceptions.NotFound):
        table.read_row(b"r")
    instance = c.instance(instance.instance_id)
    cluster = instance.cluster(instance.instance_id + "-c1", location_id="us-central1-a")
    instance.create(clusters=[cluster]).result(30)
    table = instance.table("t")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(1)})
    assert table.read_row(b"r") is None


@pytest.fixture
def enforced(monkeypatch):
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    c = client(url, monkeypatch)
    instance = new_instance(c)
    tables = instance.table("a"), instance.table("b")
    for t in tables:
        t.create(column_families={"cf": column_family.MaxVersionsGCRule(1)})
    # The generated client, which reports a refusal with details as it is.
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(
        channel=grpc.insecure_channel(url.split("://")[1])))

    def write(table):
        cell = {"family_name": "cf", "column_qualifier": b"q", "value": b"v"}
        data.mutate_row(table_name=table.name, row_key=b"r", mutations=[{"set_cell": cell}],
                        retry=None)

    yield url, tables, write
    next(server, None)


def grant(url, resource, role, version="v2"):
    binding = {"role": role, "members": ["allUsers"]}
    requests.post(f"{url}/{version}/{resource}:setIamPolicy",
                  json={"policy": {"bindings": [binding]}}, timeout=10).raise_for_status()


def test_iam_enforce_judges_full_table_names(enforced):
    url, (a, b), write = enforced
    grant(url, a.name, "roles/bigtable.reader")
    # Past IAM, a call without an engine says an engine is needed.
    with pytest.raises(exceptions.MethodNotImplemented):
        a.read_row(b"r")
    with pytest.raises(exceptions.PermissionDenied, match="tables.readRows"):
        b.read_row(b"r")
    with pytest.raises(exceptions.PermissionDenied, match="tables.mutateRows"):
        write(a)
    # An operation that reads and writes needs both permissions.
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(
        channel=grpc.insecure_channel(url.split("://")[1])))
    rule = {"family_name": "cf", "column_qualifier": b"q", "append_value": b"x"}
    with pytest.raises(exceptions.PermissionDenied, match="tables.mutateRows"):
        data.read_modify_write_row(table_name=a.name, row_key=b"r", rules=[rule], retry=None)
    logged = requests.get(f"{url}/_mcle/requests", params={"service": "bigtable", "limit": 200},
                          timeout=10).json()
    assert b.name in {r.get("resource") for r in logged}


def test_iam_an_explicit_deny_wins(enforced):
    url, (a, _), write = enforced
    attach = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{PROJECT}"
    rule = {"denyRule": {"deniedPrincipals": ["principalSet://goog/public:all"],
                         "deniedPermissions": ["bigtable.googleapis.com/tables.readRows"]}}
    requests.post(f"{url}/v2/policies/{attach}/denypolicies", params={"policyId": "no-reads"},
                  json={"rules": [rule]}, headers={"x-goog-api-client": "test"},
                  timeout=10).raise_for_status()
    grant(url, f"projects/{PROJECT}", "roles/bigtable.user", version="v1")
    with pytest.raises(exceptions.PermissionDenied):
        a.read_row(b"r")
    with pytest.raises(exceptions.MethodNotImplemented):
        write(a)


def test_sandboxes_do_not_share_rows(engine):
    channel = grpc.insecure_channel(engine.split("://")[1])
    instances = bigtable_admin_v2.BigtableInstanceAdminClient(
        transport=BigtableInstanceAdminGrpcTransport(channel=channel))
    tables = bigtable_admin_v2.BigtableTableAdminClient(
        transport=BigtableTableAdminGrpcTransport(channel=channel))
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(channel=channel))
    parent = f"projects/{PROJECT}"
    name = f"{parent}/instances/shared-name/tables/t"
    seen = {}
    for sandbox in ("bt-one", "bt-two"):
        requests.post(f"{engine}/_mcle/sandboxes", json={"id": sandbox}, timeout=10).raise_for_status()
        md = [("x-mcle-sandbox", sandbox)]
        instances.create_instance(
            parent=parent, instance_id="shared-name", instance={"display_name": "n"},
            clusters={"shared-name-c1": {"location": f"{parent}/locations/us-central1-a"}},
            metadata=md).result(30)
        tables.create_table(parent=f"{parent}/instances/shared-name", table_id="t",
                            table={"column_families": {"cf": {}}}, metadata=md)
        seen[sandbox] = list(data.read_rows(table_name=name, metadata=md))
        data.mutate_row(table_name=name, row_key=b"r", metadata=md, mutations=[
            {"set_cell": {"family_name": "cf", "column_qualifier": b"q",
                          "value": sandbox.encode(), "timestamp_micros": -1}}])
    assert seen == {"bt-one": [], "bt-two": []}
    for sandbox in seen:
        chunks = [c for r in data.read_rows(table_name=name, metadata=[("x-mcle-sandbox", sandbox)])
                  for c in r.chunks]
        assert [c.value for c in chunks] == [sandbox.encode()]
