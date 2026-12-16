# verifies(L2): oci/core: CreateVcn, GetVcn, ListVcns, UpdateVcn, DeleteVcn, CreateSubnet, GetSubnet, ListSubnets, UpdateSubnet, DeleteSubnet
# verifies(L2): oci/core: CreateInternetGateway, GetInternetGateway, ListInternetGateways, UpdateInternetGateway, DeleteInternetGateway
# verifies(L2): oci/core: CreateNatGateway, GetNatGateway, ListNatGateways, UpdateNatGateway, DeleteNatGateway
# verifies(L2): oci/core: CreateServiceGateway, GetServiceGateway, ListServiceGateways, UpdateServiceGateway, DeleteServiceGateway, ListServices, GetService
# verifies(L2): oci/core: CreateRouteTable, GetRouteTable, ListRouteTables, UpdateRouteTable, DeleteRouteTable
# verifies(L2): oci/core: CreateSecurityList, GetSecurityList, ListSecurityLists, UpdateSecurityList, DeleteSecurityList
# verifies(L2): oci/core: CreateDhcpOptions, GetDhcpOptions, ListDhcpOptions, UpdateDhcpOptions, DeleteDhcpOptions
import uuid

import oci
import pytest
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import rsa

FINGERPRINT = "aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99"
M = oci.core.models


@pytest.fixture
def net(mcle, tmp_path):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_file = tmp_path / "key.pem"
    key_file.write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.TraditionalOpenSSL,
                                           serialization.NoEncryption()))
    cfg = {"region": "us-ashburn-1", "tenancy": "ocid1.tenancy.oc1..t", "user": "ocid1.user.oc1..u",
           "fingerprint": FINGERPRINT, "key_file": str(key_file)}
    signer = oci.signer.Signer(cfg["tenancy"], cfg["user"], FINGERPRINT, str(key_file))
    return oci.core.VirtualNetworkClient(cfg, signer=signer, service_endpoint=mcle)


@pytest.fixture
def comp():
    return "ocid1.compartment.oc1.." + uuid.uuid4().hex[:8]


def vcn(net, comp, name="main"):
    return net.create_vcn(M.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16", display_name=name)).data


def gone(call, *args):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call(*args)
    assert e.value.status == 404


def test_vcn_and_subnet(net, comp):
    v = vcn(net, comp)
    assert v.id.startswith("ocid1.vcn.") and v.lifecycle_state == "AVAILABLE" and v.cidr_block == "10.0.0.0/16"
    assert v.default_route_table_id and v.default_security_list_id and v.default_dhcp_options_id
    vcn(net, comp, "other")
    assert sorted(x.display_name for x in net.list_vcns(comp).data) == ["main", "other"]
    net.update_vcn(v.id, M.UpdateVcnDetails(display_name="renamed"))
    assert net.get_vcn(v.id).data.display_name == "renamed"

    s = net.create_subnet(M.CreateSubnetDetails(compartment_id=comp, vcn_id=v.id, cidr_block="10.0.1.0/24",
                                                display_name="a")).data
    assert s.id.startswith("ocid1.subnet.") and s.vcn_id == v.id and s.lifecycle_state == "AVAILABLE"
    net.create_subnet(M.CreateSubnetDetails(compartment_id=comp, vcn_id=v.id, cidr_block="10.0.2.0/24", display_name="b"))
    assert sorted(x.display_name for x in net.list_subnets(comp, vcn_id=v.id).data) == ["a", "b"]
    net.update_subnet(s.id, M.UpdateSubnetDetails(display_name="a2"))
    assert net.get_subnet(s.id).data.display_name == "a2"

    with pytest.raises(oci.exceptions.ServiceError) as e:
        net.delete_vcn(v.id)
    assert e.value.status == 409
    for x in net.list_subnets(comp, vcn_id=v.id).data:
        net.delete_subnet(x.id)
    gone(net.get_subnet, s.id)
    net.delete_vcn(v.id)
    gone(net.get_vcn, v.id)


def test_gateways(net, comp):
    v = vcn(net, comp)
    ig = net.create_internet_gateway(M.CreateInternetGatewayDetails(
        compartment_id=comp, vcn_id=v.id, is_enabled=True, display_name="ig")).data
    assert ig.id.startswith("ocid1.internetgateway.") and ig.is_enabled
    assert [x.id for x in net.list_internet_gateways(comp, vcn_id=v.id).data] == [ig.id]
    net.update_internet_gateway(ig.id, M.UpdateInternetGatewayDetails(is_enabled=False))
    assert not net.get_internet_gateway(ig.id).data.is_enabled

    nat = net.create_nat_gateway(M.CreateNatGatewayDetails(compartment_id=comp, vcn_id=v.id, display_name="nat")).data
    assert nat.nat_ip and nat.block_traffic is False
    assert [x.id for x in net.list_nat_gateways(comp, vcn_id=v.id).data] == [nat.id]
    net.update_nat_gateway(nat.id, M.UpdateNatGatewayDetails(block_traffic=True))
    assert net.get_nat_gateway(nat.id).data.block_traffic

    services = net.list_services().data
    assert services and net.get_service(services[0].id).data.name == services[0].name
    sg = net.create_service_gateway(M.CreateServiceGatewayDetails(
        compartment_id=comp, vcn_id=v.id, services=[M.ServiceIdRequestDetails(service_id=services[0].id)],
        display_name="sgw")).data
    assert sg.id.startswith("ocid1.servicegateway.") and sg.services[0].service_id == services[0].id
    assert [x.id for x in net.list_service_gateways(comp, vcn_id=v.id).data] == [sg.id]
    net.update_service_gateway(sg.id, M.UpdateServiceGatewayDetails(block_traffic=True))
    assert net.get_service_gateway(sg.id).data.block_traffic

    for delete, gid in ((net.delete_internet_gateway, ig.id), (net.delete_nat_gateway, nat.id),
                        (net.delete_service_gateway, sg.id)):
        delete(gid)
    gone(net.get_internet_gateway, ig.id)
    gone(net.get_nat_gateway, nat.id)
    gone(net.get_service_gateway, sg.id)


def test_route_tables_security_lists_and_dhcp(net, comp):
    v = vcn(net, comp)
    ig = net.create_internet_gateway(M.CreateInternetGatewayDetails(compartment_id=comp, vcn_id=v.id, is_enabled=True)).data
    rt = net.create_route_table(M.CreateRouteTableDetails(
        compartment_id=comp, vcn_id=v.id, display_name="rt",
        route_rules=[M.RouteRule(destination="0.0.0.0/0", destination_type="CIDR_BLOCK", network_entity_id=ig.id)])).data
    assert rt.route_rules[0].network_entity_id == ig.id
    assert rt.id in [x.id for x in net.list_route_tables(comp, vcn_id=v.id).data]
    net.update_route_table(rt.id, M.UpdateRouteTableDetails(route_rules=[]))
    assert net.get_route_table(rt.id).data.route_rules == []

    sl = net.create_security_list(M.CreateSecurityListDetails(
        compartment_id=comp, vcn_id=v.id, display_name="sl",
        ingress_security_rules=[M.IngressSecurityRule(protocol="6", source="0.0.0.0/0",
                                                      tcp_options=M.TcpOptions(destination_port_range=M.PortRange(min=22, max=22)))],
        egress_security_rules=[M.EgressSecurityRule(protocol="all", destination="0.0.0.0/0")])).data
    assert sl.ingress_security_rules[0].tcp_options.destination_port_range.min == 22
    assert sl.id in [x.id for x in net.list_security_lists(comp, vcn_id=v.id).data]
    net.update_security_list(sl.id, M.UpdateSecurityListDetails(ingress_security_rules=[], egress_security_rules=[]))
    got = net.get_security_list(sl.id).data
    assert got.ingress_security_rules == [] and got.egress_security_rules == []

    dhcp = net.create_dhcp_options(M.CreateDhcpDetails(
        compartment_id=comp, vcn_id=v.id, display_name="dhcp",
        options=[M.DhcpDnsOption(type="DomainNameServer", server_type="VcnLocalPlusInternet")])).data
    assert dhcp.options[0].server_type == "VcnLocalPlusInternet"
    assert dhcp.id in [x.id for x in net.list_dhcp_options(comp, vcn_id=v.id).data]
    net.update_dhcp_options(dhcp.id, M.UpdateDhcpDetails(display_name="dhcp2", options=[
        M.DhcpSearchDomainOption(type="SearchDomain", search_domain_names=["example.com"])]))
    got = net.get_dhcp_options(dhcp.id).data
    assert got.display_name == "dhcp2" and got.options[0].search_domain_names == ["example.com"]

    s = net.create_subnet(M.CreateSubnetDetails(compartment_id=comp, vcn_id=v.id, cidr_block="10.0.1.0/24",
                                                route_table_id=rt.id, security_list_ids=[sl.id], dhcp_options_id=dhcp.id)).data
    assert s.route_table_id == rt.id and s.security_list_ids == [sl.id] and s.dhcp_options_id == dhcp.id
    for delete, rid in ((net.delete_route_table, rt.id), (net.delete_security_list, sl.id),
                        (net.delete_dhcp_options, dhcp.id)):
        with pytest.raises(oci.exceptions.ServiceError) as e:
            delete(rid)
        assert e.value.status == 409
    net.delete_subnet(s.id)
    net.delete_route_table(rt.id)
    net.delete_security_list(sl.id)
    net.delete_dhcp_options(dhcp.id)
    gone(net.get_route_table, rt.id)
    gone(net.get_security_list, sl.id)
    gone(net.get_dhcp_options, dhcp.id)
