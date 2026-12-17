# verifies(L2): ibm/vpc: list_regions, list_region_zones
# verifies(L2): ibm/vpc: create_vpc, get_vpc, list_vpcs, update_vpc, delete_vpc, get_vpc_default_network_acl, get_vpc_default_routing_table, get_vpc_default_security_group
# verifies(L2): ibm/vpc: create_vpc_address_prefix, get_vpc_address_prefix, list_vpc_address_prefixes, delete_vpc_address_prefix
# verifies(L2): ibm/vpc: create_vpc_routing_table, get_vpc_routing_table, list_vpc_routing_tables, update_vpc_routing_table, delete_vpc_routing_table
# verifies(L2): ibm/vpc: create_subnet, get_subnet, list_subnets, update_subnet, delete_subnet
# verifies(L2): ibm/vpc: create_public_gateway, get_public_gateway, list_public_gateways, update_public_gateway, delete_public_gateway, set_subnet_public_gateway, unset_subnet_public_gateway
# verifies(L2): ibm/vpc: create_subnet_reserved_ip, get_subnet_reserved_ip, list_subnet_reserved_ips, update_subnet_reserved_ip, delete_subnet_reserved_ip
# verifies(L2): ibm/vpc: create_floating_ip, get_floating_ip, list_floating_ips, update_floating_ip, delete_floating_ip
# verifies(L2): ibm/vpc: create_network_acl, get_network_acl, list_network_acls, update_network_acl, delete_network_acl
# verifies(L2): ibm/vpc: create_network_acl_rule, get_network_acl_rule, list_network_acl_rules, update_network_acl_rule, delete_network_acl_rule
import uuid

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_vpc.vpc_v1 import VpcV1

ZONE = "us-south-1"


@pytest.fixture
def vpc(mcle):
    c = VpcV1(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(f"{mcle}/v1")
    c.set_default_headers({"Host": "us-south.iaas.cloud.ibm.com"})
    return c


def name():
    return "t-" + uuid.uuid4().hex[:8]


def status(call, **kw):
    with pytest.raises(ApiException) as e:
        call(**kw)
    return e.value.status_code


@pytest.fixture
def net(vpc):
    v = vpc.create_vpc(name=name(), address_prefix_management="auto").get_result()
    return v


def make_subnet(vpc, v, **extra):
    return vpc.create_subnet(subnet_prototype={
        "name": name(), "vpc": {"id": v["id"]}, "total_ipv4_address_count": 256,
        "zone": {"name": ZONE}, **extra}).get_result()


def test_catalogue(vpc):
    assert "us-south" in [r["name"] for r in vpc.list_regions().get_result()["regions"]]
    zones = vpc.list_region_zones(region_name="us-south").get_result()["zones"]
    assert ZONE in [z["name"] for z in zones]
    assert status(vpc.list_region_zones, region_name="nowhere") == 404


def test_vpc_and_defaults(vpc):
    n = name()
    v = vpc.create_vpc(name=n).get_result()
    assert v["id"] and v["name"] == n and v["status"] == "available"
    assert vpc.get_vpc(id=v["id"]).get_result()["name"] == n
    assert v["id"] in [x["id"] for x in vpc.list_vpcs().get_result()["vpcs"]]
    assert vpc.update_vpc(id=v["id"], vpc_patch={"name": n + "-b"}).get_result()["name"] == n + "-b"
    assert vpc.get_vpc_default_network_acl(id=v["id"]).get_result()["id"]
    assert vpc.get_vpc_default_routing_table(id=v["id"]).get_result()["is_default"] is True
    assert vpc.get_vpc_default_security_group(id=v["id"]).get_result()["id"]
    vpc.delete_vpc(id=v["id"])
    assert status(vpc.get_vpc, id=v["id"]) == 404


def test_address_prefixes_and_routing_tables(vpc):
    vid = vpc.create_vpc(name=name(), address_prefix_management="manual").get_result()["id"]
    assert vpc.list_vpc_address_prefixes(vpc_id=vid).get_result()["address_prefixes"] == []
    p = vpc.create_vpc_address_prefix(vpc_id=vid, cidr="10.240.0.0/24", zone={"name": ZONE}, name="p1").get_result()
    assert p["cidr"] == "10.240.0.0/24" and p["zone"]["name"] == ZONE
    assert vpc.get_vpc_address_prefix(vpc_id=vid, id=p["id"]).get_result()["name"] == "p1"
    assert p["id"] in [x["id"] for x in vpc.list_vpc_address_prefixes(vpc_id=vid).get_result()["address_prefixes"]]
    vpc.delete_vpc_address_prefix(vpc_id=vid, id=p["id"])
    assert status(vpc.get_vpc_address_prefix, vpc_id=vid, id=p["id"]) == 404

    rt = vpc.create_vpc_routing_table(vpc_id=vid, name="rt1").get_result()
    assert rt["name"] == "rt1" and rt["is_default"] is False
    assert vpc.get_vpc_routing_table(vpc_id=vid, id=rt["id"]).get_result()["id"] == rt["id"]
    assert rt["id"] in [x["id"] for x in vpc.list_vpc_routing_tables(vpc_id=vid).get_result()["routing_tables"]]
    upd = vpc.update_vpc_routing_table(vpc_id=vid, id=rt["id"], routing_table_patch={"name": "rt2"}).get_result()
    assert upd["name"] == "rt2"
    vpc.delete_vpc_routing_table(vpc_id=vid, id=rt["id"])
    assert status(vpc.get_vpc_routing_table, vpc_id=vid, id=rt["id"]) == 404


def test_subnets_and_public_gateways(vpc, net):
    vid = net["id"]
    s = make_subnet(vpc, net)
    assert s["vpc"]["id"] == vid and s["zone"]["name"] == ZONE and s["ipv4_cidr_block"]
    assert s["id"] in [x["id"] for x in vpc.list_subnets().get_result()["subnets"]]
    assert vpc.get_subnet(id=s["id"]).get_result()["id"] == s["id"]
    assert vpc.update_subnet(id=s["id"], subnet_patch={"name": "s2"}).get_result()["name"] == "s2"

    g = vpc.create_public_gateway(vpc={"id": vid}, zone={"name": ZONE}, name="pgw").get_result()
    assert g["name"] == "pgw" and g["vpc"]["id"] == vid
    assert vpc.get_public_gateway(id=g["id"]).get_result()["id"] == g["id"]
    assert g["id"] in [x["id"] for x in vpc.list_public_gateways().get_result()["public_gateways"]]
    assert vpc.update_public_gateway(id=g["id"], public_gateway_patch={"name": "pgw2"}).get_result()["name"] == "pgw2"

    vpc.set_subnet_public_gateway(id=s["id"], public_gateway_identity={"id": g["id"]})
    assert vpc.get_subnet(id=s["id"]).get_result()["public_gateway"]["id"] == g["id"]
    vpc.unset_subnet_public_gateway(id=s["id"])
    assert not vpc.get_subnet(id=s["id"]).get_result().get("public_gateway")

    vpc.delete_public_gateway(id=g["id"])
    assert status(vpc.get_public_gateway, id=g["id"]) == 404
    vpc.delete_subnet(id=s["id"])
    assert status(vpc.get_subnet, id=s["id"]) == 404


def test_reserved_ips(vpc, net):
    s = make_subnet(vpc, net)
    r = vpc.create_subnet_reserved_ip(subnet_id=s["id"], name="r1", auto_delete=False).get_result()
    assert r["address"] and r["name"] == "r1"
    assert vpc.get_subnet_reserved_ip(subnet_id=s["id"], id=r["id"]).get_result()["address"] == r["address"]
    assert r["id"] in [x["id"] for x in vpc.list_subnet_reserved_ips(subnet_id=s["id"]).get_result()["reserved_ips"]]
    upd = vpc.update_subnet_reserved_ip(subnet_id=s["id"], id=r["id"],
                                        reserved_ip_patch={"name": "r2", "auto_delete": True}).get_result()
    assert upd["name"] == "r2" and upd["auto_delete"] is True
    vpc.delete_subnet_reserved_ip(subnet_id=s["id"], id=r["id"])
    assert status(vpc.get_subnet_reserved_ip, subnet_id=s["id"], id=r["id"]) == 404


def test_floating_ips(vpc):
    f = vpc.create_floating_ip(floating_ip_prototype={"name": "fip", "zone": {"name": ZONE}}).get_result()
    assert f["address"] and f["name"] == "fip" and f["zone"]["name"] == ZONE
    assert vpc.get_floating_ip(id=f["id"]).get_result()["address"] == f["address"]
    assert f["id"] in [x["id"] for x in vpc.list_floating_ips().get_result()["floating_ips"]]
    assert vpc.update_floating_ip(id=f["id"], floating_ip_patch={"name": "fip2"}).get_result()["name"] == "fip2"
    vpc.delete_floating_ip(id=f["id"])
    assert status(vpc.get_floating_ip, id=f["id"]) == 404


def test_network_acls_and_rules(vpc, net):
    vid = net["id"]
    acl = vpc.create_network_acl(network_acl_prototype={"name": "acl1", "vpc": {"id": vid}}).get_result()
    assert acl["name"] == "acl1" and acl["vpc"]["id"] == vid
    assert vpc.get_network_acl(id=acl["id"]).get_result()["id"] == acl["id"]
    assert acl["id"] in [x["id"] for x in vpc.list_network_acls().get_result()["network_acls"]]
    assert vpc.update_network_acl(id=acl["id"], network_acl_patch={"name": "acl2"}).get_result()["name"] == "acl2"

    rule = vpc.create_network_acl_rule(network_acl_id=acl["id"], network_acl_rule_prototype={
        "action": "allow", "direction": "inbound", "protocol": "tcp", "source": "0.0.0.0/0",
        "destination": "10.0.0.0/8", "port_min": 443, "port_max": 443, "name": "https"}).get_result()
    assert rule["action"] == "allow" and rule["protocol"] == "tcp" and rule["port_min"] == 443
    got = vpc.get_network_acl_rule(network_acl_id=acl["id"], id=rule["id"]).get_result()
    assert got["name"] == "https"
    rules = vpc.list_network_acl_rules(network_acl_id=acl["id"]).get_result()["rules"]
    assert rule["id"] in [r["id"] for r in rules]
    upd = vpc.update_network_acl_rule(network_acl_id=acl["id"], id=rule["id"],
                                      network_acl_rule_patch={"action": "deny", "name": "no-https"}).get_result()
    assert upd["action"] == "deny" and upd["name"] == "no-https"
    vpc.delete_network_acl_rule(network_acl_id=acl["id"], id=rule["id"])
    assert status(vpc.get_network_acl_rule, network_acl_id=acl["id"], id=rule["id"]) == 404

    vpc.delete_network_acl(id=acl["id"])
    assert status(vpc.get_network_acl, id=acl["id"]) == 404
