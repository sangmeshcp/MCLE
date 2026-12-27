# verifies(L2): gcp/spanner: projects.instanceConfigs.get, projects.instanceConfigs.list
# verifies(L2): gcp/spanner: projects.instances.create, projects.instances.get, projects.instances.list, projects.instances.patch, projects.instances.delete
# verifies(L2): gcp/spanner: projects.instances.getIamPolicy, projects.instances.setIamPolicy, projects.instances.testIamPermissions
# verifies(L2): gcp/spanner: projects.instances.databases.create, projects.instances.databases.get, projects.instances.databases.list
# verifies(L2): gcp/spanner: projects.instances.databases.getDdl, projects.instances.databases.updateDdl, projects.instances.databases.dropDatabase, projects.instances.databases.patch, projects.instances.databases.restore
# verifies(L2): gcp/spanner: projects.instances.databases.getIamPolicy, projects.instances.databases.setIamPolicy, projects.instances.databases.testIamPermissions
# verifies(L2): gcp/spanner: projects.instances.operations.get, projects.instances.operations.list, projects.instances.operations.cancel, projects.instances.operations.delete
# verifies(L2): gcp/spanner: projects.instances.databases.operations.get, projects.instances.databases.operations.list, projects.instances.databases.operations.cancel, projects.instances.databases.operations.delete
# verifies(L2): gcp/spanner: projects.instances.databaseOperations.list, projects.instances.backupOperations.list
# verifies(L2): gcp/spanner: projects.instances.backups.create, projects.instances.backups.get, projects.instances.backups.list, projects.instances.backups.patch, projects.instances.backups.delete, projects.instances.backups.copy
# verifies(L2): gcp/spanner: projects.instances.backups.getIamPolicy, projects.instances.backups.setIamPolicy, projects.instances.backups.testIamPermissions
# verifies(L2): gcp/spanner: projects.instances.backups.operations.get, projects.instances.backups.operations.list, projects.instances.backups.operations.cancel, projects.instances.backups.operations.delete
"""Spanner administration, backups and restore through google-cloud-spanner; no engine needed."""
import datetime as dt
import uuid

import google_auth_httplib2
import httplib2
import pytest
import requests
from google.api_core import exceptions
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import spanner
from google.cloud.spanner_admin_database_v1.types import Backup
from google.iam.v1 import policy_pb2
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError

from conftest import start

P = "mcle-project"
CONFIG = f"projects/{P}/instanceConfigs/emulator-config"
DDL = ["CREATE TABLE Singers (Id INT64 NOT NULL, Name STRING(MAX)) PRIMARY KEY (Id)"]


@pytest.fixture(scope="module")
def url():
    yield from start()


def client(url, monkeypatch):
    monkeypatch.setenv("SPANNER_EMULATOR_HOST", url.split("://")[1])
    monkeypatch.setenv("SPANNER_DISABLE_BUILTIN_METRICS", "true")
    return spanner.Client(project=P)


def discovery(url):
    """MCLE's finished operations are read back over REST, here with the discovery client."""
    http = google_auth_httplib2.AuthorizedHttp(AnonymousCredentials(), httplib2.Http(proxy_info=None))
    return build("spanner", "v1", http=http, client_options=ClientOptions(api_endpoint=url),
                 static_discovery=True).projects().instances()


def listed(operations, name):
    return operations.list(name=f"{name}/operations").execute().get("operations", [])


def new_instance(c, **kw):
    instance = c.instance("i-" + uuid.uuid4().hex[:10], configuration_name=CONFIG, **{"node_count": 1, **kw})
    instance.create().result(30)
    return instance


def later(**kw):
    return dt.datetime.now(dt.timezone.utc) + dt.timedelta(**kw)


def test_instances_and_databases(url, monkeypatch):
    c = client(url, monkeypatch)
    api = c.instance_admin_api
    assert api.get_instance_config(name=CONFIG).name == CONFIG
    with pytest.raises(exceptions.NotFound):
        api.get_instance_config(name=f"projects/{P}/instanceConfigs/nowhere")
    with pytest.raises(exceptions.InvalidArgument):
        new_instance(c, display_name="no")
    with pytest.raises(exceptions.InvalidArgument):
        new_instance(c, node_count=None, processing_units=150)
    instance = new_instance(c, node_count=None, processing_units=300)
    instance.reload()
    assert instance.processing_units == 300 and instance.node_count == 0
    operations = discovery(url).operations()
    (made,) = listed(operations, instance.name)
    assert made["done"] and operations.get(name=made["name"]).execute()["done"]
    assert operations.cancel(name=made["name"]).execute() == {}
    operations.delete(name=made["name"]).execute()
    with pytest.raises(HttpError) as gone:
        operations.get(name=made["name"]).execute()
    assert gone.value.resp.status == 404

    database = instance.database("music", ddl_statements=DDL, enable_drop_protection=False)
    database.create().result(30)
    with pytest.raises(exceptions.InvalidArgument):
        instance.database("other", ddl_statements=["SELECT 1"]).create()
    with pytest.raises(exceptions.InvalidArgument):
        database.update_ddl(["DELETE FROM Singers"])
    database.update_ddl(["CREATE INDEX ByName ON Singers (Name)"], operation_id="add_index").result(30)
    with pytest.raises(exceptions.AlreadyExists):
        database.update_ddl(["DROP INDEX ByName"], operation_id="add_index")
    database.reload()
    assert len(database.ddl_statements) == 2
    names = [o.operation.name for o in database.list_database_operations()]
    assert f"{database.name}/operations/add_index" in names and len(names) == 2
    assert len(list(instance.list_database_operations())) == 2
    mine = f"{database.name}/operations/add_index"
    operations = discovery(url).databases().operations()
    assert operations.get(name=mine).execute()["done"]
    assert len(listed(operations, database.name)) == 2
    assert operations.cancel(name=mine).execute() == {}
    operations.delete(name=mine).execute()
    assert len(list(database.list_database_operations())) == 1

    database.enable_drop_protection = True
    database.update(["enable_drop_protection"]).result(30)
    database.reload()
    assert database.enable_drop_protection is True
    with pytest.raises(exceptions.FailedPrecondition):
        database.drop()
    with pytest.raises(exceptions.FailedPrecondition):
        instance.delete()
    database.enable_drop_protection = False
    database.update(["enable_drop_protection"]).result(30)

    second = instance.database("films")
    second.create().result(30)
    pages = c.database_admin_api.list_databases(request={"parent": instance.name, "page_size": 1}).pages
    assert [len(p.databases) for p in pages] == [1, 1]
    second.drop()
    database.drop()
    assert list(instance.list_databases()) == []
    instance.delete()
    assert not instance.exists()


def test_backups_and_restore(url, monkeypatch):
    c = client(url, monkeypatch)
    api = c.database_admin_api
    instance = new_instance(c)
    database = instance.database("music", ddl_statements=DDL)
    database.create().result(30)

    for bad in (later(hours=1), later(days=400)):
        with pytest.raises(exceptions.InvalidArgument):
            instance.backup("too-soon", database=database.name, expire_time=bad).create()
    backup = instance.backup("nightly", database=database.name, expire_time=later(days=2))
    backup.create().result(30)
    backup.reload()
    assert backup.database == database.name and backup.is_ready()
    with pytest.raises(exceptions.AlreadyExists):
        backup.create()
    database.update_ddl(["CREATE INDEX ByName ON Singers (Name)"]).result(30)

    copy = instance.copy_backup("nightly-copy", backup.name, expire_time=later(days=3))
    copy.create().result(30)
    assert {b.name for b in instance.list_backups()} == {backup.name, f"{instance.name}/backups/nightly-copy"}
    assert [b.name for b in instance.list_backups(filter_="name:copy")] == [f"{instance.name}/backups/nightly-copy"]
    with pytest.raises(exceptions.InvalidArgument):
        list(instance.list_backups(filter_="size_bytes > 0"))
    assert len(list(instance.list_backup_operations())) == 2

    new_expiry = later(days=10).replace(microsecond=0)
    backup.update_expire_time(new_expiry)
    backup.reload()
    assert backup.expire_time == new_expiry
    with pytest.raises(exceptions.InvalidArgument):
        api.update_backup(backup=Backup(name=backup.name), update_mask={"paths": ["database"]})

    operations = discovery(url).backups().operations()
    (made,) = listed(operations, backup.name)
    assert made["done"] and operations.get(name=made["name"]).execute()["done"]
    assert operations.cancel(name=made["name"]).execute() == {}
    operations.delete(name=made["name"]).execute()
    assert listed(operations, backup.name) == []

    restored = instance.database("restored")
    restored.restore(source=backup).result(30)
    restored.reload()
    assert list(restored.ddl_statements) == DDL
    assert restored.restore_info.backup_info.backup == backup.name
    with pytest.raises(exceptions.AlreadyExists):
        restored.restore(source=backup)

    with pytest.raises(exceptions.FailedPrecondition):
        instance.delete()
    backup.delete()
    assert not backup.exists()
    copy.delete()
    instance.delete()


def test_policies(url, monkeypatch):
    c = client(url, monkeypatch)
    instance = new_instance(c)
    database = instance.database("music")
    database.create().result(30)
    backup = instance.backup("kept", database=database.name, expire_time=later(days=2))
    backup.create().result(30)
    for api, name in ((c.instance_admin_api, instance.name), (c.database_admin_api, database.name),
                      (c.database_admin_api, backup.name)):
        policy = api.get_iam_policy(request={"resource": name})
        policy.bindings.append(policy_pb2.Binding(role="roles/spanner.viewer", members=["user:a@example.com"]))
        api.set_iam_policy(request={"resource": name, "policy": policy})
        assert list(api.get_iam_policy(request={"resource": name}).bindings[0].members) == ["user:a@example.com"]
        granted = api.test_iam_permissions(request={"resource": name, "permissions": ["spanner.instances.get"]})
        assert list(granted.permissions) == []


def test_iam_enforce_on_administration(monkeypatch):
    server = start()
    url = next(server)
    try:
        c = client(url, monkeypatch)
        instance = new_instance(c)
        database = instance.database("music")
        database.create().result(30)
        backup = instance.backup("kept", database=database.name, expire_time=later(days=2))
        backup.create().result(30)
        h = {"x-goog-api-client": "test"}
        base = f"{url}/v1/{instance.name}"
        expiry = later(days=2).strftime("%Y-%m-%dT%H:%M:%SZ")

        def bind(role):
            requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
            requests.post(f"{url}/v1/projects/{P}:setIamPolicy", headers=h, json={
                "policy": {"bindings": [{"role": role, "members": ["allUsers"]}]}}).raise_for_status()
            requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

        def status(method, path, body=None):
            return requests.request(method, f"{base}{path}", headers=h, json=body).status_code

        writes = [
            ("POST", "/databases", {"createStatement": "CREATE DATABASE made"}),
            ("PATCH", "/databases/music?updateMask=enableDropProtection", {}),
            ("POST", "/backups?backupId=made", {"database": database.name, "expireTime": expiry}),
            ("POST", "/backups:copy", {"backupId": "copied", "sourceBackup": backup.name, "expireTime": expiry}),
            ("DELETE", "/backups/copied", None),
            ("POST", "/databases:restore", {"databaseId": "back", "backup": backup.name}),
            ("DELETE", "/databases/made", None),
        ]
        bind("roles/spanner.viewer")
        assert status("GET", "") == 200 and status("GET", "/databases") == 200
        for call in writes:
            assert status(*call) == 403, call
        assert status("GET", "/backups") == 403
        bind("roles/spanner.databaseAdmin")
        assert status(*writes[0]) == 200 and status(*writes[2]) == 403
        bind("roles/spanner.backupAdmin")
        for call in writes[2:5]:
            assert status(*call) == 200, call
        assert status(*writes[5]) == 403
        bind("roles/spanner.admin")
        for call in (writes[1], writes[5], writes[6]):
            assert status(*call) == 200, call
    finally:
        next(server, None)
