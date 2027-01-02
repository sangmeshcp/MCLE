# verifies(L2): gcp/file: projects.locations.instances.create, projects.locations.instances.get, projects.locations.instances.list, projects.locations.instances.patch, projects.locations.instances.delete, projects.locations.instances.restore, projects.locations.instances.revert
# verifies(L2): gcp/file: projects.locations.instances.snapshots.create, projects.locations.instances.snapshots.get, projects.locations.instances.snapshots.list, projects.locations.instances.snapshots.patch, projects.locations.instances.snapshots.delete
# verifies(L2): gcp/file: projects.locations.backups.create, projects.locations.backups.get, projects.locations.backups.list, projects.locations.backups.patch, projects.locations.backups.delete
# verifies(L2): gcp/file: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Filestore through Google's discovery client."""
import json
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "file.v1.json"


@pytest.fixture
def fs(mcle):
    options = {"api_endpoint": f"{mcle}/_gcp/file/"}
    return build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options).projects().locations()


@pytest.fixture
def project():
    return "fs" + uuid.uuid4().hex[:8]


def refused(call, status, text=""):
    with pytest.raises(HttpError) as e:
        call.execute()
    body = json.loads(e.value.content)["error"]
    assert (e.value.resp.status, text in body["message"]) == (status, True), body


def instance(tier="BASIC_HDD", gb=1024, **more):
    return {"tier": tier, "fileShares": [{"name": "share1", "capacityGb": str(gb)}],
            "networks": [{"network": "default", "modes": ["MODE_IPV4"], "reservedIpRange": "10.1.0.0/29"}], **more}


def test_instance_lifecycle_and_limits(fs, project):
    zone = f"projects/{project}/locations/us-central1-a"
    instances = fs.instances()
    refused(instances.create(parent=zone, instanceId="a", body=instance(gb=10)), 400, "capacity")
    refused(instances.create(parent=zone, instanceId="a", body=instance("REGIONAL")), 400, "region")
    refused(instances.create(parent=zone, instanceId="a", body={**instance(), "kmsKeyName": "k"}), 400, "kmsKeyName")
    refused(instances.create(parent=zone, instanceId="a", body={**instance(), "networks": []}), 400, "network")
    op = instances.create(parent=zone, instanceId="a", body=instance(labels={"env": "dev"})).execute()
    assert op["done"]
    name = f"{zone}/instances/a"
    made = instances.get(name=name).execute()
    assert made["name"] == name and made["state"] == "READY"
    assert made["networks"][0]["ipAddresses"] == ["10.1.0.2"]
    refused(instances.create(parent=zone, instanceId="a", body=instance()), 409)
    assert [i["name"] for i in instances.list(parent=zone).execute()["instances"]] == [name]
    everywhere = instances.list(parent=f"projects/{project}/locations/-").execute()["instances"]
    assert [i["name"] for i in everywhere] == [name]
    assert instances.list(parent=zone, filter="labels.env=prod").execute()["instances"] == []

    instances.patch(name=name, updateMask="file_shares,description",
                    body={"fileShares": [{"name": "share1", "capacityGb": "2048"}], "description": "d"}).execute()
    assert instances.get(name=name).execute()["fileShares"][0]["capacityGb"] == "2048"
    refused(instances.patch(name=name, updateMask="fileShares",
                            body={"fileShares": [{"name": "share1", "capacityGb": "1024"}]}), 400, "reduced")
    refused(instances.patch(name=name, updateMask="tier", body={"tier": "BASIC_SSD"}), 400, "tier")
    refused(instances.snapshots().create(parent=name, snapshotId="s", body={}), 400, "no snapshots")
    instances.patch(name=name, updateMask="deletionProtectionEnabled", body={"deletionProtectionEnabled": True}).execute()
    refused(instances.delete(name=name), 400, "protected")
    instances.patch(name=name, updateMask="deletionProtectionEnabled", body={"deletionProtectionEnabled": False}).execute()
    instances.delete(name=name).execute()
    refused(instances.get(name=name), 404)


def test_snapshots_backups_restore_and_operations(fs, project):
    zone = f"projects/{project}/locations/us-central1-a"
    region = f"projects/{project}/locations/us-central1"
    instances = fs.instances()
    instances.create(parent=zone, instanceId="z", body=instance("ZONAL")).execute()
    name = f"{zone}/instances/z"
    snapshots = instances.snapshots()
    snapshots.create(parent=name, snapshotId="s1", body={"description": "one"}).execute()
    snapshot = f"{name}/snapshots/s1"
    assert snapshots.get(name=snapshot).execute()["state"] == "READY"
    snapshots.patch(name=snapshot, updateMask="labels", body={"labels": {"a": "b"}}).execute()
    assert [s["labels"] for s in snapshots.list(parent=name).execute()["snapshots"]] == [{"a": "b"}]
    instances.revert(name=name, body={"targetSnapshotId": "s1"}).execute()
    refused(instances.revert(name=name, body={"targetSnapshotId": "nope"}), 404)
    refused(instances.delete(name=name), 400, "snapshots")

    backups = fs.backups()
    body = {"sourceInstance": name, "sourceFileShare": "share1"}
    refused(backups.create(parent=zone, backupId="b", body=body), 400, "region")
    refused(backups.create(parent=region, backupId="b", body={**body, "sourceFileShare": "x"}), 400, "share")
    backups.create(parent=region, backupId="b", body=body).execute()
    backup = f"{region}/backups/b"
    made = backups.get(name=backup).execute()
    assert (made["capacityGb"], made["sourceInstanceTier"], made["state"]) == ("1024", "ZONAL", "READY")
    backups.patch(name=backup, updateMask="description", body={"description": "d"}).execute()
    assert [b["description"] for b in backups.list(parent=region).execute()["backups"]] == ["d"]
    instances.restore(name=name, body={"fileShare": "share1", "sourceBackup": backup}).execute()
    restored = instance("ZONAL")
    restored["fileShares"][0]["sourceBackup"] = backup
    instances.create(parent=zone, instanceId="copy", body=restored).execute()
    backups.delete(name=backup).execute()
    refused(backups.get(name=backup), 404)
    # An instance made from a backup can still change after the backup is gone.
    instances.patch(name=f"{zone}/instances/copy", updateMask="description", body={"description": "d"}).execute()
    snapshots.delete(name=snapshot).execute()
    instances.delete(name=name, force=True).execute()

    operations = fs.operations()
    name = operations.list(name=zone).execute()["operations"][0]["name"]
    assert operations.get(name=name).execute()["done"]
    operations.cancel(name=name, body={}).execute()
    operations.delete(name=name).execute()
    refused(operations.get(name=name), 404)
