# verifies(L2): gcp/compute: globalOperations.get, globalOperations.wait
# verifies(L2): gcp/compute: regionOperations.get, regionOperations.wait
# verifies(L2): gcp/compute: zoneOperations.get, zoneOperations.wait
# verifies(L2): gcp/compute: zones.get, regions.get
import uuid

import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1


def client(cls, mcle):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def project():
    return "p" + uuid.uuid4().hex[:8]


def test_global_operations(mcle, project):
    nets = client(compute_v1.NetworksClient, mcle)
    ops = client(compute_v1.GlobalOperationsClient, mcle)
    op = nets.insert(project=project, network_resource=compute_v1.Network(name="n1", auto_create_subnetworks=False))._extended_operation
    assert op.name and op.operation_type == "insert" and op.target_link.endswith("/global/networks/n1")
    got = ops.get(project=project, operation=op.name)
    assert got.name == op.name and got.status == compute_v1.Operation.Status.DONE and got.self_link == op.self_link
    waited = ops.wait(project=project, operation=op.name)
    assert waited.name == op.name and waited.status == compute_v1.Operation.Status.DONE

    other = "p" + uuid.uuid4().hex[:8]
    with pytest.raises(ex.NotFound):
        ops.get(project=other, operation=op.name)
    with pytest.raises(ex.NotFound):
        ops.wait(project=project, operation="operation-missing")


def test_regional_operations(mcle, project):
    addrs = client(compute_v1.AddressesClient, mcle)
    ops = client(compute_v1.RegionOperationsClient, mcle)
    op = addrs.insert(project=project, region="us-central1", address_resource=compute_v1.Address(name="a1"))._extended_operation
    assert op.region.endswith("/regions/us-central1")
    assert ops.get(project=project, region="us-central1", operation=op.name).name == op.name
    assert ops.wait(project=project, region="us-central1", operation=op.name).status == compute_v1.Operation.Status.DONE
    with pytest.raises(ex.NotFound):
        ops.get(project=project, region="europe-west1", operation=op.name)
    with pytest.raises(ex.NotFound):
        ops.wait(project=project, region="us-central1", operation="operation-missing")
    gops = client(compute_v1.GlobalOperationsClient, mcle)
    with pytest.raises(ex.NotFound):
        gops.get(project=project, operation=op.name)


def test_zonal_operations(mcle, project):
    disks = client(compute_v1.DisksClient, mcle)
    ops = client(compute_v1.ZoneOperationsClient, mcle)
    op = disks.insert(project=project, zone="us-central1-a", disk_resource=compute_v1.Disk(name="d1", size_gb=10))._extended_operation
    assert op.zone.endswith("/zones/us-central1-a")
    assert ops.get(project=project, zone="us-central1-a", operation=op.name).name == op.name
    assert ops.wait(project=project, zone="us-central1-a", operation=op.name).status == compute_v1.Operation.Status.DONE
    with pytest.raises(ex.NotFound):
        ops.get(project=project, zone="us-central1-b", operation=op.name)
    with pytest.raises(ex.NotFound):
        ops.wait(project=project, zone="us-central1-a", operation="operation-missing")


def test_zones_and_regions(mcle, project):
    zones = client(compute_v1.ZonesClient, mcle)
    regions = client(compute_v1.RegionsClient, mcle)
    z = zones.get(project=project, zone="us-central1-a")
    assert z.name == "us-central1-a" and z.status == "UP" and z.region.endswith("/regions/us-central1")
    r = regions.get(project=project, region="europe-west1")
    assert r.name == "europe-west1" and r.status == "UP"
    assert [u.rsplit("/", 1)[1] for u in r.zones] == ["europe-west1-a", "europe-west1-b", "europe-west1-c"]
    for bad in ("nowhere", "us-central1-zz9"):
        with pytest.raises(ex.NotFound):
            zones.get(project=project, zone=bad)
    with pytest.raises(ex.NotFound):
        regions.get(project=project, region="nowhere")
