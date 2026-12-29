# verifies(L2): gcp/sql: sql.backupRuns.insert, sql.backupRuns.get, sql.backupRuns.list, sql.backupRuns.delete
# verifies(L2): gcp/sql: sql.backups.createBackup, sql.backups.getBackup, sql.backups.listBackups, sql.backups.updateBackup, sql.backups.deleteBackup
# verifies(L2): gcp/sql: sql.instances.restoreBackup, sql.instances.clone, sql.instances.start, sql.instances.stop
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


def names(sql, project, instance):
    return sorted(d["name"] for d in sql.databases().list(project=project, instance=instance).execute().get("items", []))


def test_backups_restore_and_clone(sql):
    p = "p" + uuid.uuid4().hex[:8]
    sql.instances().insert(project=p, body={"name": "i", "databaseVersion": "POSTGRES_15"}).execute()
    sql.databases().insert(project=p, instance="i", body={"name": "app"}).execute()
    runs = sql.backupRuns()
    op = runs.insert(project=p, instance="i", body={"description": "d"}).execute()
    run_id = op["backupContext"]["backupId"]
    assert runs.get(project=p, instance="i", id=run_id).execute()["status"] == "SUCCESSFUL"
    assert [r["id"] for r in runs.list(project=p, instance="i").execute()["items"]] == [run_id]

    sql.databases().delete(project=p, instance="i", database="app").execute()
    restore = {"restoreBackupContext": {"backupRunId": run_id}}
    assert sql.instances().restoreBackup(project=p, instance="i", body=restore).execute()["operationType"] == "RESTORE_VOLUME"
    assert names(sql, p, "i") == ["app"]

    backups = sql.Backups() if hasattr(sql, "Backups") else sql.backups()
    parent = f"projects/{p}"
    backups.createBackup(parent=parent, body={"instance": f"{parent}/instances/i", "description": "x"}).execute()
    listed = backups.listBackups(parent=parent).execute()["backups"]
    name = listed[0]["name"]
    assert "contents" not in listed[0]
    backups.updateBackup(name=name, updateMask="description", body={"description": "y"}).execute()
    assert backups.getBackup(name=name).execute()["description"] == "y"

    clone = {"cloneContext": {"destinationInstanceName": "copy"}}
    assert sql.instances().clone(project=p, instance="i", body=clone).execute()["targetId"] == "copy"
    assert names(sql, p, "copy") == ["app"]
    assert sql.instances().get(project=p, instance="copy").execute()["connectionName"].endswith(":copy")

    sql.instances().stop(project=p, instance="i").execute()
    assert sql.instances().get(project=p, instance="i").execute()["settings"]["activationPolicy"] == "NEVER"
    sql.instances().start(project=p, instance="i").execute()

    backups.deleteBackup(name=name).execute()
    runs.delete(project=p, instance="i", id=run_id).execute()
    with pytest.raises(HttpError) as e:
        runs.get(project=p, instance="i", id=run_id).execute()
    assert e.value.resp.status == 404
