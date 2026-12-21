# verifies(L2): gcp/container: projects.locations.operations.get, projects.locations.operations.list
# verifies(L2): gcp/servicenetworking: operations.get
"""Operations whose paths other services also serve are reached through the `/_gcp/<service>/` prefix."""
import pathlib
import uuid

import httplib2
import pytest
import requests
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import container_v1
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def gke(mcle):
    return container_v1.ClusterManagerClient(
        transport="rest", credentials=AnonymousCredentials(),
        client_options=ClientOptions(api_endpoint=mcle + "/_gcp/container"))


@pytest.fixture
def sn(mcle):
    doc = (SPECS / "servicenetworking.v1.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/_gcp/servicenetworking/"})


def test_gke_operations_through_the_prefix(gke):
    where = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    created = gke.create_cluster(request={"parent": where, "cluster": {"name": "c1"}})
    gke.create_cluster(request={"parent": where, "cluster": {"name": "c2"}})

    got = gke.get_operation(request={"name": f"{where}/operations/{created.name}"})
    assert got.name == created.name and got.status == container_v1.Operation.Status.DONE
    assert got.operation_type == container_v1.Operation.Type.CREATE_CLUSTER

    listed = gke.list_operations(request={"parent": where}).operations
    assert len(listed) == 2 and created.name in {o.name for o in listed}

    with pytest.raises(ex.NotFound):
        gke.get_operation(request={"name": f"{where}/operations/missing"})
    assert list(gke.list_operations(request={"parent": where + "x"}).operations) == []


def test_servicenetworking_operation_through_the_prefix(sn):
    network = f"projects/{uuid.uuid4().int % 10**11}/global/networks/vpc-main"
    conns = sn.services().connections()
    op = conns.create(parent="services/servicenetworking.googleapis.com",
                      body={"network": network, "reservedPeeringRanges": ["r"]}).execute()
    got = sn.operations().get(name=op["name"]).execute()
    assert got["name"] == op["name"] and got["done"] is True

    with pytest.raises(HttpError) as e:
        sn.operations().get(name="operations/missing").execute()
    assert e.value.resp.status == 404


def test_unknown_service_prefix_is_a_404(mcle):
    r = requests.get(mcle + "/_gcp/nosuchservice/v1/operations/op1")
    assert r.status_code == 404 and "nosuchservice" in r.text


def test_pin_wins_over_metadata_header(mcle):
    hdr = {"Metadata-Flavor": "Google"}
    assert requests.get(mcle + "/computeMetadata/v1/project/project-id", headers=hdr).status_code == 200
    r = requests.get(mcle + "/_gcp/container/computeMetadata/v1/project/project-id", headers=hdr)
    assert r.status_code != 200
