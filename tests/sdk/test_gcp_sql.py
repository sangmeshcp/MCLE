# verifies(L2): gcp/sql: sql.instances.insert, sql.instances.get, sql.instances.list, sql.instances.patch, sql.instances.update, sql.instances.delete, sql.instances.restart
# verifies(L2): gcp/sql: sql.databases.insert, sql.databases.get, sql.databases.list, sql.databases.patch, sql.databases.update, sql.databases.delete
# verifies(L2): gcp/sql: sql.users.insert, sql.users.get, sql.users.list, sql.users.update, sql.users.delete
# verifies(L2): gcp/sql: sql.operations.get, sql.operations.list, sql.tiers.list
"""Cloud SQL Admin through the discovery client built from the vendored sqladmin/v1beta4 document."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def sql(mcle):
    doc = (SPECS / "sqladmin.v1beta4.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_instance_lifecycle(sql):
    project = "p" + uuid.uuid4().hex[:8]
    inst = sql.instances()
    body = {"name": "db1", "databaseVersion": "POSTGRES_15", "region": "us-central1", "settings": {"tier": "db-f1-micro"}}
    op = inst.insert(project=project, body=body).execute()
    assert op["kind"] == "sql#operation" and op["operationType"] == "CREATE"
    got = inst.get(project=project, instance="db1").execute()
    assert got["name"] == "db1" and got["state"] == "RUNNABLE" and got["databaseVersion"] == "POSTGRES_15"
    assert status(inst.insert(project=project, body=body)) == 409
    assert status(inst.get(project=project, instance="missing")) == 404

    inst.insert(project=project, body={**body, "name": "db2"}).execute()
    assert sorted(i["name"] for i in inst.list(project=project).execute()["items"]) == ["db1", "db2"]

    inst.patch(project=project, instance="db1", body={"settings": {"tier": "db-g1-small"}}).execute()
    assert inst.get(project=project, instance="db1").execute()["settings"]["tier"] == "db-g1-small"
    inst.update(project=project, instance="db1", body={**body, "settings": {"tier": "db-custom-1-3840"}}).execute()
    assert inst.get(project=project, instance="db1").execute()["settings"]["tier"] == "db-custom-1-3840"
    assert inst.restart(project=project, instance="db1").execute()["operationType"] == "RESTART"

    inst.delete(project=project, instance="db2").execute()
    assert status(inst.get(project=project, instance="db2")) == 404


def test_databases_users_operations(sql):
    project = "p" + uuid.uuid4().hex[:8]
    sql.instances().insert(project=project, body={"name": "i", "databaseVersion": "MYSQL_8_0", "settings": {"tier": "db-f1-micro"}}).execute()

    dbs = sql.databases()
    dbs.insert(project=project, instance="i", body={"name": "app", "charset": "utf8"}).execute()
    assert dbs.get(project=project, instance="i", database="app").execute()["charset"] == "utf8"
    dbs.insert(project=project, instance="i", body={"name": "extra"}).execute()
    assert {d["name"] for d in dbs.list(project=project, instance="i").execute()["items"]} >= {"app", "extra"}
    dbs.patch(project=project, instance="i", database="app", body={"charset": "latin1"}).execute()
    assert dbs.get(project=project, instance="i", database="app").execute()["charset"] == "latin1"
    dbs.update(project=project, instance="i", database="app", body={"name": "app", "collation": "utf8_bin"}).execute()
    dbs.delete(project=project, instance="i", database="extra").execute()
    assert status(dbs.get(project=project, instance="i", database="extra")) == 404

    users = sql.users()
    users.insert(project=project, instance="i", body={"name": "alice", "host": "%", "password": "pw1"}).execute()
    assert users.get(project=project, instance="i", name="alice", host="%").execute()["name"] == "alice"
    assert {u["name"] for u in users.list(project=project, instance="i").execute()["items"]} >= {"alice"}
    users.update(project=project, instance="i", name="alice", host="%", body={"name": "alice", "host": "%", "password": "pw2"}).execute()
    users.delete(project=project, instance="i", name="alice", host="%").execute()
    assert "alice" not in {u["name"] for u in users.list(project=project, instance="i").execute().get("items", [])}

    ops = sql.operations().list(project=project, instance="i").execute()["items"]
    assert ops and all(o["kind"] == "sql#operation" for o in ops)
    assert sql.operations().get(project=project, operation=ops[0]["name"]).execute()["status"] == "DONE"
    assert sql.tiers().list(project=project).execute()["items"]
