"""Bigtable administration through google-cloud-bigtable; none of it needs an engine."""
import datetime
import uuid

import grpc
import pytest
import requests
from google.api_core import exceptions
from google.cloud import bigtable, bigtable_admin_v2, bigtable_v2
from google.cloud.bigtable import column_family, enums
from google.cloud.bigtable_admin_v2.services.bigtable_instance_admin.transports import (
    BigtableInstanceAdminGrpcTransport,
)
from google.cloud.bigtable_admin_v2.services.bigtable_table_admin.transports import (
    BigtableTableAdminGrpcTransport,
)
from google.cloud.bigtable_v2.services.bigtable.transports import BigtableGrpcTransport
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

# verifies(L2): gcp/bigtable: projects.instances.update, projects.instances.partialUpdateInstance
# verifies(L2): gcp/bigtable: projects.instances.getIamPolicy, projects.instances.setIamPolicy, projects.instances.testIamPermissions
# verifies(L2): gcp/bigtable: projects.instances.clusters.create, projects.instances.clusters.update
# verifies(L2): gcp/bigtable: projects.instances.clusters.partialUpdateCluster, projects.instances.clusters.delete
# verifies(L2): gcp/bigtable: projects.instances.tables.patch, projects.instances.tables.generateConsistencyToken
# verifies(L2): gcp/bigtable: projects.instances.tables.checkConsistency, projects.instances.tables.pingAndWarm
# verifies(L2): gcp/bigtable: projects.instances.tables.getIamPolicy, projects.instances.tables.setIamPolicy
# verifies(L2): gcp/bigtable: projects.instances.tables.testIamPermissions, projects.instances.tables.restore
# verifies(L2): gcp/bigtable: operations.get, projects.locations.list
# verifies(L2): gcp/bigtable: projects.instances.appProfiles.create, projects.instances.appProfiles.get
# verifies(L2): gcp/bigtable: projects.instances.appProfiles.list, projects.instances.appProfiles.patch
# verifies(L2): gcp/bigtable: projects.instances.appProfiles.delete, projects.instances.clusters.backups.create
# verifies(L2): gcp/bigtable: projects.instances.clusters.backups.copy, projects.instances.clusters.backups.get
# verifies(L2): gcp/bigtable: projects.instances.clusters.backups.list, projects.instances.clusters.backups.patch
# verifies(L2): gcp/bigtable: projects.instances.clusters.backups.delete, projects.instances.clusters.backups.getIamPolicy
# verifies(L2): gcp/bigtable: projects.instances.clusters.backups.setIamPolicy, projects.instances.clusters.backups.testIamPermissions

PROJECT = "mcle-project"
ZONE = "us-central1-b"


def client(url, monkeypatch):
    monkeypatch.setenv("BIGTABLE_EMULATOR_HOST", url.split("://")[1])
    return bigtable.Client(project=PROJECT, admin=True)


def channel(url):
    return grpc.insecure_channel(url.split("://")[1])


def table_admin(url):
    return bigtable_admin_v2.BigtableTableAdminClient(
        transport=BigtableTableAdminGrpcTransport(channel=channel(url)))


def rest(url):
    import pathlib

    import httplib2

    doc = (pathlib.Path(__file__).parents[2] / "specs/gcp/api/bigtableadmin.v2.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": url})


def new_instance(c):
    iid = "i-" + uuid.uuid4().hex[:10]
    instance = c.instance(iid, display_name="test")
    instance.create(clusters=[instance.cluster(iid + "-c1", location_id="us-central1-a",
                                               serve_nodes=1)]).result(30)
    return instance


def soon(days=1):
    return datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=days)


def test_instances_and_clusters(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    instance.display_name = "renamed"
    instance.update().result(30)
    instance.reload()
    assert instance.display_name == "renamed"

    admin = c.instance_admin_client
    full = admin.update_instance(request={"name": instance.name, "display_name": "again",
                                          "type_": 1, "labels": {"a": "b"}})
    assert full.display_name == "again" and dict(full.labels) == {"a": "b"}

    second = instance.cluster(instance.instance_id + "-c2", location_id=ZONE, serve_nodes=2)
    second.create().result(30)
    second.serve_nodes = 3
    second.update().result(30)
    second.reload()
    assert second.serve_nodes == 3
    admin.partial_update_cluster(
        cluster={"name": second.name, "serve_nodes": 4},
        update_mask={"paths": ["serve_nodes"]}).result(30)
    assert admin.get_cluster(name=second.name).serve_nodes == 4
    with pytest.raises(exceptions.InvalidArgument):
        admin.partial_update_cluster(cluster={"name": second.name},
                                     update_mask={"paths": ["location"]})
    second.delete()
    assert not second.exists()
    last = instance.cluster(instance.instance_id + "-c1")
    with pytest.raises(exceptions.FailedPrecondition):
        last.delete()

    api = rest(mcle).projects()
    zones = api.locations().list(name=f"projects/{PROJECT}").execute()["locations"]
    assert ZONE in [z["locationId"] for z in zones]
    started = api.instances().create(parent=f"projects/{PROJECT}", body={
        "instanceId": "i-" + uuid.uuid4().hex[:10], "instance": {},
        "clusters": {"cluster-one": {"location": f"projects/{PROJECT}/locations/{ZONE}"}}}).execute()
    assert rest(mcle).operations().get(name=started["name"]).execute()["done"]
    with pytest.raises(HttpError) as missing:
        rest(mcle).operations().get(name="operations/nothing/operations/1").execute()
    assert missing.value.resp.status == 404
    instance.delete()


def test_table_settings_and_consistency(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    table = instance.table("t")
    table.create()
    other = instance.table("u")
    other.create()
    admin = table_admin(mcle)
    admin.update_table(table={"name": table.name, "deletion_protection": True},
                       update_mask={"paths": ["deletion_protection"]}).result(30)
    with pytest.raises(exceptions.FailedPrecondition):
        table.delete()
    token = admin.generate_consistency_token(name=table.name).consistency_token
    assert admin.check_consistency(name=table.name, consistency_token=token).consistent
    with pytest.raises(exceptions.InvalidArgument):
        admin.check_consistency(name=other.name, consistency_token=token)
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(channel=channel(mcle)))
    data.ping_and_warm(name=instance.name)


def test_app_profiles(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    cluster_id = instance.instance_id + "-c1"
    assert [p.app_profile_id for p in instance.list_app_profiles()] == ["default"]
    single = enums.RoutingPolicyType.SINGLE
    profile = instance.app_profile("batch", routing_policy_type=single, cluster_id=cluster_id,
                                   description="nightly")
    profile.create(ignore_warnings=True)
    with pytest.raises(exceptions.AlreadyExists):
        profile.create(ignore_warnings=True)
    profile.reload()
    assert (profile.cluster_id, profile.description) == (cluster_id, "nightly")
    with pytest.raises(exceptions.NotFound):
        instance.app_profile("lost", routing_policy_type=single,
                             cluster_id="no-such-one").create(ignore_warnings=True)
    profile.description = "weekly"
    profile.update(ignore_warnings=True).result(30)
    profile.reload()
    assert profile.description == "weekly"

    # A profile without transactional writes refuses them, and an unknown one is not found.
    table = instance.table("t")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(1)})
    data = bigtable_v2.BigtableClient(transport=BigtableGrpcTransport(channel=channel(mcle)))
    rule = {"family_name": "cf", "column_qualifier": b"q", "append_value": b"x"}
    with pytest.raises(exceptions.FailedPrecondition):
        data.read_modify_write_row(table_name=table.name, row_key=b"r", rules=[rule],
                                   app_profile_id="batch", retry=None)
    with pytest.raises(exceptions.NotFound):
        data.read_modify_write_row(table_name=table.name, row_key=b"r", rules=[rule],
                                   app_profile_id="nobody", retry=None)

    # The routing target cannot be deleted from under it.
    instance.cluster(instance.instance_id + "-c2", location_id=ZONE,
                     serve_nodes=1).create().result(30)
    with pytest.raises(exceptions.FailedPrecondition):
        instance.cluster(cluster_id).delete()
    profile.delete(ignore_warnings=True)
    assert not profile.exists()
    with pytest.raises(exceptions.FailedPrecondition):
        instance.app_profile("default").delete(ignore_warnings=True)
    instance.cluster(cluster_id).delete()


def test_backups_and_restore(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    cluster_id = instance.instance_id + "-c1"
    table = instance.table("t")
    table.create(column_families={"cf": column_family.MaxVersionsGCRule(2)})
    backup = table.backup("nightly", cluster_id=cluster_id, expire_time=soon())
    backup.create().result(30)
    backup.reload()
    assert backup.source_table == table.name and backup.state == 2
    with pytest.raises(exceptions.AlreadyExists):
        table.backup("nightly", cluster_id=cluster_id, expire_time=soon()).create()
    with pytest.raises(exceptions.InvalidArgument):
        table.backup("short", cluster_id=cluster_id, expire_time=soon(0)).create()
    backup.update_expire_time(soon(3))
    assert backup.expire_time > soon(2)
    assert [b.backup_id for b in table.list_backups()] == ["nightly"]

    admin = table_admin(mcle)
    parent = f"{instance.name}/clusters/{cluster_id}"
    copy = admin.copy_backup(request={"parent": parent, "backup_id": "copy",
                                      "source_backup": backup.name,
                                      "expire_time": soon(2)}).result(30)
    assert copy.source_table == table.name
    names = [b.name for b in admin.list_backups(parent=f"{instance.name}/clusters/-")]
    assert sorted(names) == [copy.name, backup.name]

    table.delete()
    admin.restore_table(request={"parent": instance.name, "table_id": "back",
                                 "backup": backup.name}).result(30)
    assert list(instance.table("back").list_column_families()) == ["cf"]

    iam = {"resource": backup.name}
    admin.set_iam_policy(request={**iam, "policy": {"bindings": [
        {"role": "roles/bigtable.admin", "members": ["allUsers"]}]}})
    assert admin.get_iam_policy(request=iam).bindings[0].role == "roles/bigtable.admin"
    held = admin.test_iam_permissions(request={**iam, "permissions": ["bigtable.backups.get"]})
    assert held.permissions == ["bigtable.backups.get"]

    with pytest.raises(exceptions.FailedPrecondition):
        instance.delete()
    backup.delete()
    admin.delete_backup(name=copy.name)
    assert not backup.exists()
    instance.delete()


def test_instance_and_table_policies(mcle, monkeypatch):
    c = client(mcle, monkeypatch)
    instance = new_instance(c)
    table = instance.table("t")
    table.create()
    binding = {"role": "roles/bigtable.reader", "members": ["allUsers"]}
    for admin, name in ((c.instance_admin_client, instance.name), (table_admin(mcle), table.name)):
        admin.set_iam_policy(request={"resource": name, "policy": {"bindings": [binding]}})
        assert admin.get_iam_policy(request={"resource": name}).bindings[0].role == binding["role"]
        held = admin.test_iam_permissions(
            request={"resource": name, "permissions": ["bigtable.tables.get"]})
        assert held.permissions == ["bigtable.tables.get"]


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforced, monkeypatch):
    def grant(*roles):
        # Keeps the right to change the policy again.
        roles = ("roles/resourcemanager.projectIamAdmin",) + roles
        bindings = [{"role": r, "members": ["allUsers"]} for r in roles]
        requests.post(f"{enforced}/v1/projects/{PROJECT}:setIamPolicy",
                      json={"policy": {"bindings": bindings}},
                      timeout=10).raise_for_status()

    # The hand-written client signs in as the emulator's owner; these two are anonymous.
    owner = client(enforced, monkeypatch)
    instance = new_instance(owner)
    cluster = f"{instance.name}/clusters/{instance.instance_id}-c1"
    table = instance.table("t")
    table.create()
    backup = table.backup("b1", cluster_id=instance.instance_id + "-c1", expire_time=soon())
    backup.create().result(30)
    admin = bigtable_admin_v2.BigtableInstanceAdminClient(
        transport=BigtableInstanceAdminGrpcTransport(channel=channel(enforced)))
    tables = table_admin(enforced)
    any_routing = {"multi_cluster_routing_use_any": {}}
    restore = {"parent": instance.name, "table_id": "no", "backup": backup.name}
    reads = (
        lambda: admin.list_app_profiles(parent=instance.name),
        lambda: tables.get_backup(name=backup.name),
    )
    writes = (
        lambda: admin.create_app_profile(parent=instance.name, app_profile_id="p",
                                         app_profile=any_routing),
        lambda: tables.delete_backup(name=backup.name),
        lambda: tables.restore_table(request=restore),
        lambda: tables.create_backup(parent=cluster, backup_id="b2", backup={
            "source_table": table.name, "expire_time": soon()}),
        lambda: admin.create_cluster(parent=instance.name, cluster_id="cluster-two", cluster={
            "location": f"projects/{PROJECT}/locations/{ZONE}", "serve_nodes": 1}),
        lambda: admin.delete_instance(name=instance.name),
    )
    # A project with no policy at all is open; the first binding closes it to the rest.
    grant()
    for call in reads + writes:
        with pytest.raises(exceptions.PermissionDenied):
            call()
    grant("roles/bigtable.reader")
    with pytest.raises(exceptions.PermissionDenied):
        writes[0]()
    grant("roles/bigtable.admin")
    for call in reads:
        call()
    writes[0]()
    writes[2]()
