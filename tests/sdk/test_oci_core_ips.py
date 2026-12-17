# verifies(L2): oci/core: CreateNetworkSecurityGroup, GetNetworkSecurityGroup, ListNetworkSecurityGroups, UpdateNetworkSecurityGroup, DeleteNetworkSecurityGroup
# verifies(L2): oci/core: AddNetworkSecurityGroupSecurityRules, ListNetworkSecurityGroupSecurityRules, UpdateNetworkSecurityGroupSecurityRules, RemoveNetworkSecurityGroupSecurityRules
# verifies(L2): oci/core: CreatePublicIp, GetPublicIp, ListPublicIps, UpdatePublicIp, DeletePublicIp, GetPublicIpByIpAddress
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


def vcn(net, comp):
    return net.create_vcn(M.CreateVcnDetails(compartment_id=comp, cidr_block="10.0.0.0/16", display_name="v")).data


def not_found(call, *args):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call(*args)
    assert e.value.status == 404


def test_network_security_group_and_rules(net, comp):
    v = vcn(net, comp)
    g = net.create_network_security_group(M.CreateNetworkSecurityGroupDetails(
        compartment_id=comp, vcn_id=v.id, display_name="web")).data
    assert g.id.startswith("ocid1.networksecuritygroup.") and g.vcn_id == v.id and g.lifecycle_state == "AVAILABLE"
    assert [x.id for x in net.list_network_security_groups(compartment_id=comp, vcn_id=v.id).data] == [g.id]
    net.update_network_security_group(g.id, M.UpdateNetworkSecurityGroupDetails(display_name="web2"))
    assert net.get_network_security_group(g.id).data.display_name == "web2"

    ingress = M.AddSecurityRuleDetails(direction="INGRESS", protocol="6", source="0.0.0.0/0", source_type="CIDR_BLOCK",
                                       tcp_options=M.TcpOptions(destination_port_range=M.PortRange(min=443, max=443)))
    egress = M.AddSecurityRuleDetails(direction="EGRESS", protocol="all", destination="0.0.0.0/0",
                                      destination_type="CIDR_BLOCK")
    added = net.add_network_security_group_security_rules(
        g.id, M.AddNetworkSecurityGroupSecurityRulesDetails(security_rules=[ingress, egress])).data.security_rules
    assert len(added) == 2 and all(r.id for r in added)
    rules = net.list_network_security_group_security_rules(g.id).data
    assert sorted(r.direction for r in rules) == ["EGRESS", "INGRESS"]
    only_in = net.list_network_security_group_security_rules(g.id, direction="INGRESS").data
    assert [r.direction for r in only_in] == ["INGRESS"] and only_in[0].tcp_options.destination_port_range.min == 443

    rule = next(r for r in added if r.direction == "INGRESS")
    updated = net.update_network_security_group_security_rules(
        g.id, M.UpdateNetworkSecurityGroupSecurityRulesDetails(security_rules=[
            M.UpdateSecurityRuleDetails(id=rule.id, direction="INGRESS", protocol="6", source="10.0.0.0/8",
                                        source_type="CIDR_BLOCK", description="internal")])).data.security_rules
    assert updated[0].source == "10.0.0.0/8" and updated[0].description == "internal"

    net.remove_network_security_group_security_rules(
        g.id, M.RemoveNetworkSecurityGroupSecurityRulesDetails(security_rule_ids=[rule.id]))
    left = net.list_network_security_group_security_rules(g.id).data
    assert [r.direction for r in left] == ["EGRESS"]

    net.delete_network_security_group(g.id)
    not_found(net.get_network_security_group, g.id)


def test_public_ip(net, comp):
    p = net.create_public_ip(M.CreatePublicIpDetails(compartment_id=comp, lifetime="RESERVED", display_name="eip")).data
    assert p.id.startswith("ocid1.publicip.") and p.lifetime == "RESERVED" and p.ip_address
    assert p.lifecycle_state == "AVAILABLE"
    assert [x.id for x in net.list_public_ips("REGION", comp, lifetime="RESERVED").data] == [p.id]
    net.update_public_ip(p.id, M.UpdatePublicIpDetails(display_name="eip2"))
    assert net.get_public_ip(p.id).data.display_name == "eip2"
    by_ip = net.get_public_ip_by_ip_address(M.GetPublicIpByIpAddressDetails(ip_address=p.ip_address)).data
    assert by_ip.id == p.id
    net.delete_public_ip(p.id)
    not_found(net.get_public_ip, p.id)
