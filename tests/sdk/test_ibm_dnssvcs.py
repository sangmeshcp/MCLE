# verifies(L2): ibm/dnssvcs: create_dnszone, get_dnszone, list_dnszones, update_dnszone, delete_dnszone
# verifies(L2): ibm/dnssvcs: create_resource_record, get_resource_record, list_resource_records, update_resource_record, delete_resource_record
# verifies(L2): ibm/dnssvcs: create_permitted_network, get_permitted_network, list_permitted_networks, delete_permitted_network
import pytest
from ibm_cloud_networking_services import DnsSvcsV1
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

VPC = "crn:v1:bluemix:public:is:us-south:a/acc::vpc:r006-1"


@pytest.fixture
def dns(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(mcle)
    guid = rc.create_resource_instance(name="dns", target="global", resource_group="rg1",
                                       resource_plan_id="dns-svcs-standard-dns").get_result()["guid"]
    client = DnsSvcsV1(authenticator=auth)
    client.set_service_url(f"{mcle}/v1")
    client.set_default_headers({"Host": "api.dns-svcs.cloud.ibm.com"})
    return client, guid


def test_zones(dns):
    c, guid = dns
    with pytest.raises(ApiException) as e:
        c.create_dnszone(guid, name="ibm.com").get_result()
    assert e.value.code == 400
    z = c.create_dnszone(guid, name="zones.test", description="d", label="l").get_result()
    zid = z["id"]
    assert zid.startswith("zones.test:") and z["state"] == "PENDING_NETWORK_ADD"
    with pytest.raises(ApiException) as e:
        c.create_dnszone(guid, name="zones.test").get_result()
    assert e.value.code == 409
    assert c.get_dnszone(guid, zid).get_result()["label"] == "l"
    assert c.update_dnszone(guid, zid, description="new").get_result()["description"] == "new"
    assert zid in [x["id"] for x in c.list_dnszones(guid).get_result()["dnszones"]]
    c.delete_dnszone(guid, zid)
    with pytest.raises(ApiException) as e:
        c.get_dnszone(guid, zid)
    assert e.value.code == 404


def test_resource_records(dns):
    c, guid = dns
    zid = c.create_dnszone(guid, name="rr.test").get_result()["id"]
    with pytest.raises(ApiException) as e:
        c.create_resource_record(guid, zid, type="A", name="www", rdata={"ip": "nope"})
    assert e.value.code == 400
    a = c.create_resource_record(guid, zid, type="A", name="www", rdata={"ip": "10.0.0.1"}).get_result()
    assert a["name"] == "www.rr.test" and a["ttl"] == 900
    with pytest.raises(ApiException) as e:
        c.create_resource_record(guid, zid, type="CNAME", name="www", rdata={"cname": "x.rr.test"})
    assert e.value.code == 409
    srv = c.create_resource_record(guid, zid, type="SRV", name="sip", service="_sip", protocol="_udp",
                                   rdata={"priority": 1, "weight": 1, "port": 5060, "target": "sip.rr.test"}).get_result()
    assert srv["name"] == "_sip._udp.sip.rr.test"
    up = c.update_resource_record(guid, zid, a["id"], rdata={"ip": "10.0.0.2"}, ttl=300).get_result()
    assert up["rdata"]["ip"] == "10.0.0.2" and up["name"] == "www.rr.test"
    assert c.get_resource_record(guid, zid, a["id"]).get_result()["ttl"] == 300
    assert len(c.list_resource_records(guid, zid).get_result()["resource_records"]) == 2
    c.delete_resource_record(guid, zid, a["id"])
    with pytest.raises(ApiException) as e:
        c.get_resource_record(guid, zid, a["id"])
    assert e.value.code == 404


def test_permitted_networks(dns):
    c, guid = dns
    zid = c.create_dnszone(guid, name="net.test").get_result()["id"]
    n = c.create_permitted_network(guid, zid, type="vpc", permitted_network={"vpc_crn": VPC}).get_result()
    assert n["state"] == "ACTIVE"
    assert c.get_dnszone(guid, zid).get_result()["state"] == "ACTIVE"
    with pytest.raises(ApiException) as e:
        c.create_permitted_network(guid, zid, type="vpc", permitted_network={"vpc_crn": VPC})
    assert e.value.code == 409
    assert c.get_permitted_network(guid, zid, n["id"]).get_result()["permitted_network"]["vpc_crn"] == VPC
    assert len(c.list_permitted_networks(guid, zid).get_result()["permitted_networks"]) == 1
    with pytest.raises(ApiException) as e:
        c.delete_dnszone(guid, zid)
    assert e.value.code == 409
    c.delete_permitted_network(guid, zid, n["id"])
    c.delete_dnszone(guid, zid)
