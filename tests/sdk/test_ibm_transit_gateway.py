# verifies(L2): ibm/transitgateway: create_transit_gateway, get_transit_gateway, list_transit_gateways, update_transit_gateway, delete_transit_gateway, list_gateway_locations
# verifies(L2): ibm/transitgateway: create_transit_gateway_connection, get_transit_gateway_connection, list_transit_gateway_connections, update_transit_gateway_connection, delete_transit_gateway_connection
import pytest
from ibm_cloud_networking_services import TransitGatewayApisV1
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator

VPC_A = "crn:v1:bluemix:public:is:us-south:a/acct::vpc:r006-aaaa"
VPC_B = "crn:v1:bluemix:public:is:us-south:a/acct::vpc:r006-bbbb"


@pytest.fixture
def tg(mcle):
    client = TransitGatewayApisV1(version="2024-01-01", authenticator=IAMAuthenticator("any-api-key", url=mcle))
    client.set_service_url(mcle + "/v1")
    client.set_default_headers({"Host": "transit.cloud.ibm.com"})
    return client


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


def test_gateways(tg):
    locs = tg.list_gateway_locations().get_result()["locations"]
    assert "us-south" in [loc["name"] for loc in locs]

    g = tg.create_transit_gateway(location="us-south", name="hub", global_=False).get_result()
    gid = g["id"]
    assert g["name"] == "hub" and g["location"] == "us-south" and g["status"] == "available" and g["global"] is False
    assert g["crn"].startswith("crn:v1:bluemix:public:transit:")

    assert tg.get_transit_gateway(gid).get_result()["name"] == "hub"
    assert gid in [x["id"] for x in tg.list_transit_gateways().get_result()["transit_gateways"]]

    upd = tg.update_transit_gateway(gid, name="hub2", global_=True).get_result()
    assert upd["name"] == "hub2" and upd["global"] is True
    assert tg.get_transit_gateway(gid).get_result()["name"] == "hub2"

    assert status(tg.create_transit_gateway, location="us-south", name="hub2") == 409
    assert status(tg.create_transit_gateway, location="nowhere-1", name="other") == 400

    tg.delete_transit_gateway(gid)
    assert status(tg.get_transit_gateway, gid) == 404
    assert status(tg.delete_transit_gateway, gid) == 404


def test_connections(tg):
    gid = tg.create_transit_gateway(location="us-east", name="spoke-hub").get_result()["id"]
    c = tg.create_transit_gateway_connection(gid, network_type="vpc", name="vpc-a", network_id=VPC_A).get_result()
    cid = c["id"]
    assert c["name"] == "vpc-a" and c["network_type"] == "vpc" and c["network_id"] == VPC_A and c["status"] == "attached"
    assert tg.get_transit_gateway(gid).get_result()["connection_count"] == 1

    assert tg.get_transit_gateway_connection(gid, cid).get_result()["network_id"] == VPC_A
    assert [x["id"] for x in tg.list_transit_gateway_connections(gid).get_result()["connections"]] == [cid]

    tg.create_transit_gateway_connection(gid, network_type="vpc", name="vpc-b", network_id=VPC_B)
    assert [x["name"] for x in tg.list_transit_gateway_connections(gid, name="vpc-b").get_result()["connections"]] == ["vpc-b"]
    assert tg.list_transit_gateway_connections(gid, name="none").get_result()["connections"] == []

    upd = tg.update_transit_gateway_connection(gid, cid, name="vpc-a2", prefix_filters_default="deny").get_result()
    assert upd["name"] == "vpc-a2" and upd["prefix_filters_default"] == "deny"
    assert tg.get_transit_gateway_connection(gid, cid).get_result()["name"] == "vpc-a2"

    assert status(tg.create_transit_gateway_connection, gid, network_type="vpc", name="dup", network_id=VPC_A) == 409
    assert status(tg.create_transit_gateway_connection, gid, network_type="vpc", name="bad", network_id="not-a-crn") == 400
    assert status(tg.delete_transit_gateway, gid) == 409

    tg.delete_transit_gateway_connection(gid, cid)
    assert status(tg.get_transit_gateway_connection, gid, cid) == 404
    assert tg.get_transit_gateway(gid).get_result()["connection_count"] == 1
