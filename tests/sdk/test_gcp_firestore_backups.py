# verifies(L2): gcp/firestore: projects.databases.backupSchedules.create, projects.databases.backupSchedules.get, projects.databases.backupSchedules.list, projects.databases.backupSchedules.patch, projects.databases.backupSchedules.delete
# verifies(L2): gcp/firestore: projects.databases.documents.partitionQuery
import datetime
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import firestore_admin_v1 as admin
from google.cloud import firestore_v1


def test_backup_schedules(mcle):
    c = admin.FirestoreAdminClient(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))
    project = "projects/fsb-" + uuid.uuid4().hex[:8]
    db = c.create_database(parent=project, database_id="(default)", database={"type_": "FIRESTORE_NATIVE", "location_id": "nam5"}).result()
    week = datetime.timedelta(days=7)
    made = c.create_backup_schedule(parent=db.name, backup_schedule={"retention": week, "daily_recurrence": {}})
    with pytest.raises(ex.Conflict):
        c.create_backup_schedule(parent=db.name, backup_schedule={"retention": week, "daily_recurrence": {}})
    with pytest.raises(ex.BadRequest):
        c.create_backup_schedule(parent=db.name, backup_schedule={"retention": week})
    assert c.get_backup_schedule(name=made.name).retention == week
    assert [s.name for s in c.list_backup_schedules(parent=db.name).backup_schedules] == [made.name]
    changed = c.update_backup_schedule(backup_schedule={"name": made.name, "retention": 2 * week}, update_mask={"paths": ["retention"]})
    assert changed.retention == 2 * week
    c.delete_backup_schedule(name=made.name)
    assert not c.list_backup_schedules(parent=db.name).backup_schedules


def test_partition_query(mcle, monkeypatch):
    monkeypatch.setenv("FIRESTORE_EMULATOR_HOST", mcle.split("//")[1])
    db = firestore_v1.Client(project="fsp-" + uuid.uuid4().hex[:8], credentials=AnonymousCredentials())
    for i in range(12):
        db.collection("users", f"u{i:02}", "orders").document("o").set({"i": i})
    group = db.collection_group("orders")
    partitions = list(group.get_partitions(3))
    assert len(partitions) > 1
    assert sorted(d.get("i") for p in partitions for d in p.query().stream()) == list(range(12))
