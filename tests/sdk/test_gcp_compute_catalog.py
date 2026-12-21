# verifies(L2): gcp/compute: images.get, images.getFromFamily, machineTypes.get, projects.get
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


def test_images(mcle):
    images = client(compute_v1.ImagesClient, mcle)
    fam = images.get_from_family(project="debian-cloud", family="debian-12")
    assert fam.family == "debian-12" and fam.status == "READY"
    assert fam.self_link.endswith(f"/projects/debian-cloud/global/images/{fam.name}")
    got = images.get(project="debian-cloud", image=fam.name)
    assert got.name == fam.name and got.family == "debian-12" and got.disk_size_gb == 10


def test_machine_types(mcle, project):
    mts = client(compute_v1.MachineTypesClient, mcle)
    mt = mts.get(project=project, zone="us-central1-a", machine_type="e2-standard-4")
    assert mt.name == "e2-standard-4" and mt.guest_cpus == 4 and mt.memory_mb == 4 * 4096
    assert mt.self_link.endswith(f"/projects/{project}/zones/us-central1-a/machineTypes/e2-standard-4")
    custom = mts.get(project=project, zone="us-central1-a", machine_type="custom-4-5120")
    assert custom.guest_cpus == 4 and custom.memory_mb == 5120
    with pytest.raises(ex.NotFound):
        mts.get(project=project, zone="nowhere-a", machine_type="e2-standard-4")


def test_projects_get(mcle, project):
    projects = client(compute_v1.ProjectsClient, mcle)
    got = projects.get(project=project)
    assert got.name == project
