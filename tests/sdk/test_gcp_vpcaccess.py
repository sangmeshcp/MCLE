# verifies(L2): gcp/vpcaccess: projects.locations.connectors.create, projects.locations.connectors.get, projects.locations.connectors.list, projects.locations.connectors.delete
# verifies(L2): gcp/vpcaccess: projects.locations.connectors.patch
import pathlib
import uuid

import httplib2
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import vpcaccess_v1 as vpc
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def c(mcle):
    return vpc.VpcAccessServiceClient(
        transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=mcle))


@pytest.fixture
def rest(mcle):
    doc = (SPECS / "vpcaccess.v1.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"}).projects().locations().connectors()


@pytest.fixture
def parent():
    return f"projects/va{uuid.uuid4().hex[:8]}/locations/us-central1"


def conn(**kw):
    base = {"network": "default", "ip_cidr_range": "10.8.0.0/28"}
    base.update(kw)
    return vpc.Connector(**base)


def test_connector_lifecycle(c, parent):
    created = c.create_connector(request={"parent": parent, "connector_id": "c1", "connector": conn()}).result()
    assert created.name == f"{parent}/connectors/c1" and created.state == vpc.Connector.State.READY
    assert created.network == "default" and created.ip_cidr_range == "10.8.0.0/28"
    assert created.min_instances == 2 and created.max_instances == 3
    assert created.min_throughput == 200 and created.max_throughput == 300
    assert created.machine_type == "e2-micro"

    got = c.get_connector(request={"name": created.name})
    assert got.name == created.name and got.ip_cidr_range == "10.8.0.0/28"

    c.create_connector(request={"parent": parent, "connector_id": "c2",
                                "connector": conn(ip_cidr_range="10.9.0.0/28", min_instances=3, max_instances=6)}).result()
    assert sorted(x.name for x in c.list_connectors(request={"parent": parent})) == [
        f"{parent}/connectors/c1", f"{parent}/connectors/c2"]
    assert list(c.list_connectors(request={"parent": parent.replace("us-central1", "europe-west1")})) == []

    c.delete_connector(request={"name": created.name}).result()
    with pytest.raises(ex.NotFound):
        c.get_connector(request={"name": created.name})
    assert [x.name for x in c.list_connectors(request={"parent": parent})] == [f"{parent}/connectors/c2"]


def test_patch_scaling(c, rest, parent):
    name = f"{parent}/connectors/p1"
    c.create_connector(request={"parent": parent, "connector_id": "p1", "connector": conn()}).result()
    rest.patch(name=name, updateMask="maxInstances", body={"maxInstances": 8}).execute()
    got = c.get_connector(request={"name": name})
    assert got.max_instances == 8 and got.min_instances == 2 and got.network == "default"
    with pytest.raises(HttpError) as e:
        rest.patch(name=f"{parent}/connectors/missing", updateMask="maxInstances", body={"maxInstances": 8}).execute()
    assert e.value.resp.status == 404


def test_errors(c, parent):
    c.create_connector(request={"parent": parent, "connector_id": "dup", "connector": conn()}).result()
    with pytest.raises(ex.Conflict):
        c.create_connector(request={"parent": parent, "connector_id": "dup", "connector": conn()}).result()
    with pytest.raises(ex.NotFound):
        c.get_connector(request={"name": f"{parent}/connectors/missing"})
    with pytest.raises(ex.NotFound):
        c.delete_connector(request={"name": f"{parent}/connectors/missing"}).result()

    def bad(cid="ok", **kw):
        with pytest.raises(ex.BadRequest):
            c.create_connector(request={"parent": parent, "connector_id": cid, "connector": conn(**kw)}).result()

    bad(cid="Bad_Name")
    bad(cid="a")
    bad(cid="x" * 25)
    bad(ip_cidr_range="not-a-cidr")
    bad(ip_cidr_range="10.8.0.0/24")
    bad(min_instances=1)
    bad(min_instances=5, max_instances=4)
    bad(max_instances=11)
    bad(min_throughput=250)
    bad(min_throughput=400, max_throughput=300)
    bad(network="")
