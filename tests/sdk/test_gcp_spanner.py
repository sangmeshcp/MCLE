"""Spanner through google-cloud-spanner.

Administration needs no engine. The data tests run against Google's emulator: an
`emulator_main` binary named by MCLE_TEST_SPANNER_EMULATOR, or a container when
MCLE_TEST_SIDECARS names a container CLI.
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
from google.cloud import spanner
from google.cloud.spanner_v1 import SpannerClient, param_types
from google.cloud.spanner_v1.services.spanner.transports import SpannerGrpcTransport

from conftest import start

# verifies(L2): gcp/spanner: projects.instances.create, projects.instances.get, projects.instances.list
# verifies(L2): gcp/spanner: projects.instances.patch, projects.instances.delete, projects.instanceConfigs.list
# verifies(L2): gcp/spanner: projects.instances.databases.create, projects.instances.databases.get
# verifies(L2): gcp/spanner: projects.instances.databases.list, projects.instances.databases.getDdl
# verifies(L2): gcp/spanner: projects.instances.databases.updateDdl, projects.instances.databases.dropDatabase
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.create
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.batchCreate
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.delete
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.executeSql
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.executeStreamingSql
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.executeBatchDml
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.streamingRead
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.beginTransaction
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.commit
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.rollback
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.beginReadWrite
# verifies(L2): gcp/spanner: projects.instances.databases.sessions.beginPartitionedDml

EMULATOR = os.environ.get("MCLE_TEST_SPANNER_EMULATOR")
SIDECARS = os.environ.get("MCLE_TEST_SIDECARS")
PROJECT = "mcle-project"
DDL = ["CREATE TABLE Singers (Id INT64 NOT NULL, Name STRING(MAX)) PRIMARY KEY (Id)"]


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def emulator(port):
    proc = subprocess.Popen([EMULATOR, f"--host_port=127.0.0.1:{port}"])
    deadline = time.time() + 20
    while True:
        try:
            socket.create_connection(("127.0.0.1", port), 1).close()
            return proc
        except OSError:
            assert time.time() < deadline, "the Spanner emulator did not start"
            time.sleep(0.05)


@pytest.fixture(scope="module")
def engine():
    """MCLE with a Spanner engine behind it."""
    if EMULATOR:
        port = free_port()
        proc = emulator(port)
        try:
            yield from start({"MCLE_EXTERNAL_SPANNER_URL": f"http://127.0.0.1:{port}"})
        finally:
            proc.kill()
            proc.wait()
    elif SIDECARS:
        yield from start({"MCLE_SIDECARS": SIDECARS})
    else:
        pytest.skip("set MCLE_TEST_SPANNER_EMULATOR or MCLE_TEST_SIDECARS to run data tests")


def client(url, monkeypatch):
    monkeypatch.setenv("SPANNER_EMULATOR_HOST", url.split("://")[1])
    monkeypatch.setenv("SPANNER_DISABLE_BUILTIN_METRICS", "true")
    return spanner.Client(project=PROJECT)


def new_instance(c):
    iid = "i-" + uuid.uuid4().hex[:10]
    configs = [x.name for x in c.list_instance_configs()]
    name = f"projects/{PROJECT}/instanceConfigs/emulator-config"
    assert name in configs
    instance = c.instance(iid, configuration_name=name, display_name="test", node_count=1)
    instance.create().result(30)
    return instance


def test_admin_without_an_engine(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    assert instance.exists()
    instance.reload()
    assert instance.display_name == "test" and instance.node_count == 1
    assert instance.name in [i.name for i in c.list_instances()]
    instance.display_name = "renamed"
    instance.update().result(30)
    instance.reload()
    assert instance.display_name == "renamed"

    database = instance.database("music", ddl_statements=DDL)
    database.create().result(30)
    assert database.exists()
    with pytest.raises(exceptions.AlreadyExists):
        database.create()
    database.update_ddl(["CREATE INDEX ByName ON Singers (Name)"]).result(30)
    database.reload()
    assert len(database.ddl_statements) == 2
    assert [d.name for d in instance.list_databases()] == [database.name]

    # Data needs an engine, and says so.
    with pytest.raises(exceptions.MethodNotImplemented, match="--sidecars"):
        with database.snapshot() as s:
            list(s.execute_sql("SELECT 1"))

    database.drop()
    assert not database.exists()
    instance.delete()
    assert not instance.exists()


def singers(database):
    with database.snapshot() as s:
        return [list(r) for r in s.execute_sql("SELECT Id, Name FROM Singers ORDER BY Id")]


def test_rows_through_the_engine(engine, monkeypatch):
    c = client(engine, monkeypatch)
    instance = new_instance(c)
    database = instance.database("music", ddl_statements=DDL)
    database.create().result(30)

    with database.batch() as batch:
        batch.insert("Singers", ("Id", "Name"), [(1, "a"), (2, "b")])
    assert singers(database) == [[1, "a"], [2, "b"]]
    with database.snapshot() as s:
        rows = s.read("Singers", ("Id",), spanner.KeySet(all_=True))
        assert [list(r) for r in rows] == [[1], [2]]

    def add(tx):
        tx.execute_update("INSERT INTO Singers (Id, Name) VALUES (3, 'c')")
        _, counts = tx.batch_update([
            ("UPDATE Singers SET Name = @n WHERE Id = 3", {"n": "d"}, {"n": param_types.STRING}),
        ])
        assert list(counts) == [1]

    database.run_in_transaction(add)
    assert singers(database)[-1] == [3, "d"]

    class Abandon(Exception):
        pass

    def abandon(tx):
        tx.execute_update("DELETE FROM Singers WHERE true")
        raise Abandon

    with pytest.raises(Abandon):
        database.run_in_transaction(abandon)
    assert len(singers(database)) == 3

    assert database.execute_partitioned_dml("UPDATE Singers SET Name = 'z' WHERE true") == 3

    # A result of several megabytes streams through.
    with database.batch() as batch:
        batch.insert("Singers", ("Id", "Name"), [(i, "x" * 20000) for i in range(10, 400)])
    assert len(singers(database)) == 393

    # The engine's errors reach the client, under the client's names.
    with pytest.raises(exceptions.InvalidArgument) as refused:
        with database.snapshot() as s:
            list(s.execute_sql("SELECT nope FROM Singers"))
    assert "nope" in refused.value.message
    with pytest.raises(exceptions.GoogleAPICallError) as duplicate:
        with database.batch() as batch:
            batch.insert("Singers", ("Id", "Name"), [(1, "again")])
    assert isinstance(duplicate.value, exceptions.AlreadyExists)

    database.update_ddl(["ALTER TABLE Singers ADD COLUMN Born INT64"]).result(30)
    database.reload()
    assert any("Born" in s for s in database.ddl_statements)
    with pytest.raises(exceptions.GoogleAPICallError):
        database.update_ddl(["ALTER TABLE Nope ADD COLUMN x INT64"]).result(30)

    # A dropped database takes its rows with it.
    database.drop()
    database = instance.database("music", ddl_statements=DDL)
    database.create().result(30)
    assert singers(database) == []
    instance.delete()


def test_a_reset_drops_rows(engine, monkeypatch):
    def make(iid):
        c = client(engine, monkeypatch)
        name = f"projects/{PROJECT}/instanceConfigs/emulator-config"
        instance = c.instance(iid, configuration_name=name, node_count=1)
        instance.create().result(30)
        database = instance.database("music", ddl_statements=DDL)
        database.create().result(30)
        return database

    database = make("reset-me")
    with database.batch() as batch:
        batch.insert("Singers", ("Id", "Name"), [(1, "a")])
    requests.post(f"{engine}/_mcle/reset", timeout=10).raise_for_status()
    assert singers(make("reset-me")) == []


@pytest.mark.skipif(not EMULATOR, reason="restarts the emulator itself")
def test_a_restarted_engine_gets_the_schema_back(monkeypatch):
    port = free_port()
    proc = emulator(port)
    server = start({"MCLE_EXTERNAL_SPANNER_URL": f"http://127.0.0.1:{port}"})
    try:
        c = client(next(server), monkeypatch)
        instance = new_instance(c)
        database = instance.database("music", ddl_statements=DDL)
        database.create().result(30)
        with database.batch() as batch:
            batch.insert("Singers", ("Id", "Name"), [(1, "a")])
        proc.kill()
        proc.wait()
        proc = emulator(port)
        assert singers(c.instance(instance.instance_id).database("music")) == []
    finally:
        next(server, None)
        proc.kill()
        proc.wait()


def test_sandboxes_do_not_share_rows(engine):
    base = f"{engine}/v1/projects/{PROJECT}/instances/shared-name"
    seen = {}
    sessions = {}
    for sandbox in ("sp-one", "sp-two"):
        requests.post(f"{engine}/_mcle/sandboxes", json={"id": sandbox}, timeout=10).raise_for_status()
        h = {"x-mcle-sandbox": sandbox, "x-goog-api-client": "test"}

        def post(url, body, h=h):
            r = requests.post(url, json=body, headers=h, timeout=30)
            assert r.ok, r.text
            return r.json()

        post(f"{engine}/v1/projects/{PROJECT}/instances", {
            "instanceId": "shared-name",
            "instance": {"config": f"projects/{PROJECT}/instanceConfigs/emulator-config",
                         "nodeCount": 1}})
        post(f"{base}/databases",
             {"createStatement": "CREATE DATABASE music", "extraStatements": DDL})
        session = post(f"{base}/databases/music/sessions", {})["name"]
        assert session.startswith(f"projects/{PROJECT}/instances/shared-name/databases/music/")
        query = {"sql": "SELECT Name FROM Singers"}
        url = f"{engine}/v1/{session}"
        seen[sandbox] = post(f"{url}:executeSql", query).get("rows", [])
        post(f"{url}:commit", {
            "singleUseTransaction": {"readWrite": {}},
            "mutations": [{"insert": {"table": "Singers", "columns": ["Id", "Name"],
                                      "values": [["1", sandbox]]}}]})
        sessions[sandbox] = (url, h)
    assert seen == {"sp-one": [], "sp-two": []}
    for sandbox, (url, h) in sessions.items():
        got = requests.post(f"{url}:executeSql", json={"sql": "SELECT Name FROM Singers"},
                            headers=h, timeout=30).json()
        assert got["rows"] == [[sandbox]]


@pytest.fixture
def enforced(monkeypatch):
    server = start({"MCLE_IAM": "enforce"})
    url = next(server)
    c = client(url, monkeypatch)
    instance = new_instance(c)
    databases = instance.database("db-a"), instance.database("db-b")
    for d in databases:
        d.create().result(30)
    yield url, databases
    next(server, None)


def grant(url, resource, role):
    binding = {"role": role, "members": ["allUsers"]}
    requests.post(f"{url}/v1/{resource}:setIamPolicy", headers={"x-goog-api-client": "test"},
                  json={"policy": {"bindings": [binding]}}, timeout=10).raise_for_status()


def call(url, method, body=None):
    return requests.post(f"{url}/v1/{method}", json=body or {},
                         headers={"x-goog-api-client": "test"}, timeout=10)


def test_iam_enforce_judges_full_database_names(enforced):
    url, (a, b) = enforced
    grant(url, a.name, "roles/spanner.databaseReader")
    # Past IAM, a call without an engine says an engine is needed.
    assert call(url, f"{a.name}/sessions").status_code == 501
    denied = call(url, f"{b.name}/sessions")
    assert denied.status_code == 403 and "sessions.create" in denied.text
    query = {"sql": "SELECT 1"}
    assert call(url, f"{a.name}/sessions/s:executeSql", query).status_code == 501
    assert call(url, f"{b.name}/sessions/s:executeSql", query).status_code == 403
    # A reader may not write, nor begin a transaction that could.
    assert call(url, f"{a.name}/sessions/s:commit").status_code == 403
    begin = {"options": {"readWrite": {}}}
    denied = call(url, f"{a.name}/sessions/s:beginTransaction", begin)
    assert denied.status_code == 403, denied.text
    begin = {"options": {"readOnly": {}}}
    assert call(url, f"{a.name}/sessions/s:beginTransaction", begin).status_code == 501
    # Over gRPC the name in the request is judged the same way.
    data = SpannerClient(transport=SpannerGrpcTransport(
        channel=grpc.insecure_channel(url.split("://")[1])))
    for d, refusal in ((a, exceptions.MethodNotImplemented), (b, exceptions.PermissionDenied)):
        with pytest.raises(refusal):
            data.execute_sql(request={"session": f"{d.name}/sessions/s", "sql": "SELECT 1"},
                             retry=None)
    logged = requests.get(f"{url}/_mcle/requests", params={"service": "spanner", "limit": 200},
                          timeout=10).json()
    assert f"{b.name}/sessions/s" in {r.get("resource") for r in logged}


def test_iam_an_explicit_deny_wins(enforced):
    url, (a, _) = enforced
    attach = f"cloudresourcemanager.googleapis.com%2Fprojects%2F{PROJECT}"
    rule = {"denyRule": {"deniedPrincipals": ["principalSet://goog/public:all"],
                         "deniedPermissions": ["spanner.googleapis.com/databases.select"]}}
    requests.post(f"{url}/v2/policies/{attach}/denypolicies", params={"policyId": "no-reads"},
                  json={"rules": [rule]}, headers={"x-goog-api-client": "test"},
                  timeout=10).raise_for_status()
    grant(url, f"projects/{PROJECT}", "roles/spanner.databaseUser")
    assert call(url, f"{a.name}/sessions/s:executeSql", {"sql": "SELECT 1"}).status_code == 403
    assert call(url, f"{a.name}/sessions/s:commit").status_code == 501
