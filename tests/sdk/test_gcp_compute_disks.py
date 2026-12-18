# verifies(L2): gcp/compute: disks.insert, disks.get, disks.list, disks.delete, disks.resize, disks.setLabels
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1

P = "gcd"
Z = "us-central1-a"


@pytest.fixture
def disks(mcle):
    return compute_v1.DisksClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


def test_disk_lifecycle(disks):
    op = disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="d1", size_gb=20, labels={"a": "1"}))
    op.result()
    assert op.done()
    d = disks.get(project=P, zone=Z, disk="d1")
    assert d.name == "d1" and d.size_gb == 20 and d.status == "READY" and d.labels["a"] == "1"
    assert d.type_.endswith("/diskTypes/pd-standard") and d.self_link.endswith(f"/zones/{Z}/disks/d1")
    assert d.label_fingerprint

    with pytest.raises(ex.Conflict):
        disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="d1", size_gb=5)).result()
    with pytest.raises(ex.NotFound):
        disks.get(project=P, zone=Z, disk="missing")
    with pytest.raises(ex.NotFound):
        disks.delete(project=P, zone=Z, disk="missing")

    disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="d2", size_gb=10)).result()
    assert sorted(x.name for x in disks.list(project=P, zone=Z)) == ["d1", "d2"]
    assert list(disks.list(project=P, zone="europe-west1-b")) == []

    disks.delete(project=P, zone=Z, disk="d2").result()
    with pytest.raises(ex.NotFound):
        disks.get(project=P, zone=Z, disk="d2")
    assert [x.name for x in disks.list(project=P, zone=Z)] == ["d1"]


def test_disk_resize(disks):
    disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="rs", size_gb=10)).result()
    disks.resize(project=P, zone=Z, disk="rs",
                 disks_resize_request_resource=compute_v1.DisksResizeRequest(size_gb=30)).result()
    assert disks.get(project=P, zone=Z, disk="rs").size_gb == 30
    with pytest.raises(ex.BadRequest):
        disks.resize(project=P, zone=Z, disk="rs",
                     disks_resize_request_resource=compute_v1.DisksResizeRequest(size_gb=20))
    with pytest.raises(ex.BadRequest):
        disks.resize(project=P, zone=Z, disk="rs",
                     disks_resize_request_resource=compute_v1.DisksResizeRequest(size_gb=30))
    assert disks.get(project=P, zone=Z, disk="rs").size_gb == 30
    with pytest.raises(ex.NotFound):
        disks.resize(project=P, zone=Z, disk="missing",
                     disks_resize_request_resource=compute_v1.DisksResizeRequest(size_gb=30))


def test_disk_labels(disks):
    disks.insert(project=P, zone=Z, disk_resource=compute_v1.Disk(name="lb", size_gb=10)).result()
    fp = disks.get(project=P, zone=Z, disk="lb").label_fingerprint
    disks.set_labels(project=P, zone=Z, resource="lb", zone_set_labels_request_resource=compute_v1.ZoneSetLabelsRequest(
        labels={"env": "dev"}, label_fingerprint=fp)).result()
    d = disks.get(project=P, zone=Z, disk="lb")
    assert dict(d.labels) == {"env": "dev"} and d.label_fingerprint != fp
    with pytest.raises(ex.PreconditionFailed):
        disks.set_labels(project=P, zone=Z, resource="lb",
                         zone_set_labels_request_resource=compute_v1.ZoneSetLabelsRequest(
                             labels={"x": "y"}, label_fingerprint=fp))
    assert dict(disks.get(project=P, zone=Z, disk="lb").labels) == {"env": "dev"}
    with pytest.raises(ex.NotFound):
        disks.set_labels(project=P, zone=Z, resource="missing",
                         zone_set_labels_request_resource=compute_v1.ZoneSetLabelsRequest(labels={}, label_fingerprint=fp))
