# verifies(L2): gcp/servicenetworking: services.connections.create, services.connections.list, services.connections.patch, services.connections.deleteConnection
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"
SVC = "services/servicenetworking.googleapis.com"


@pytest.fixture
def api(mcle):
    doc = (SPECS / "servicenetworking.v1.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})


@pytest.fixture
def network():
    return f"projects/{uuid.uuid4().int % 10**11}/global/networks/vpc-main"


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_connection_lifecycle(api, network):
    conns = api.services().connections()
    op = conns.create(parent=SVC, body={"network": network, "reservedPeeringRanges": ["range-a"]}).execute()
    assert op["done"] is True and op["name"].startswith("operations/")
    assert op["response"]["network"] == network and op["response"]["reservedPeeringRanges"] == ["range-a"]
    assert op["response"]["peering"] == "servicenetworking-googleapis-com"

    listed = conns.list(parent=SVC, network=network).execute()["connections"]
    assert len(listed) == 1 and listed[0]["reservedPeeringRanges"] == ["range-a"]
    assert listed[0]["service"] == SVC

    patched = conns.patch(name=f"{SVC}/connections/-", updateMask="reservedPeeringRanges",
                          body={"network": network, "reservedPeeringRanges": ["range-a", "range-b"]}).execute()
    assert patched["done"] is True and patched["response"]["reservedPeeringRanges"] == ["range-a", "range-b"]
    assert conns.list(parent=SVC, network=network).execute()["connections"][0]["reservedPeeringRanges"] == ["range-a", "range-b"]

    deleted = conns.deleteConnection(name=f"{SVC}/connections/-", body={"consumerNetwork": network}).execute()
    assert deleted["done"] is True
    assert conns.list(parent=SVC, network=network).execute().get("connections", []) == []


def test_networks_are_filtered_and_idempotent(api):
    conns = api.services().connections()
    a = f"projects/{uuid.uuid4().int % 10**11}/global/networks/net-a"
    b = f"projects/{uuid.uuid4().int % 10**11}/global/networks/net-b"
    conns.create(parent=SVC, body={"network": a, "reservedPeeringRanges": ["r1"]}).execute()
    conns.create(parent=SVC, body={"network": b, "reservedPeeringRanges": ["r2"]}).execute()
    conns.create(parent=SVC, body={"network": a, "reservedPeeringRanges": ["r1", "r3"]}).execute()
    only_a = conns.list(parent=SVC, network=a).execute()["connections"]
    assert len(only_a) == 1 and only_a[0]["reservedPeeringRanges"] == ["r1", "r3"]
    other = conns.list(parent="services/other.googleapis.com", network=a).execute()
    assert other.get("connections", []) == []


def test_errors(api, network):
    conns = api.services().connections()
    assert status(conns.create(parent=SVC, body={})) == 400
    assert status(conns.create(parent=SVC, body={"network": "not-a-network"})) == 400
    assert status(conns.patch(name=f"{SVC}/connections/-", updateMask="reservedPeeringRanges",
                              body={"network": network, "reservedPeeringRanges": ["x"]})) == 404
    assert status(conns.deleteConnection(name=f"{SVC}/connections/-", body={})) == 400
    assert status(conns.deleteConnection(name=f"{SVC}/connections/-", body={"consumerNetwork": network})) == 404
