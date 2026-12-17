# verifies(L2): oci/core: CreateDrg, GetDrg, ListDrgs, UpdateDrg, DeleteDrg, GetDrgRedundancyStatus
# verifies(L2): oci/core: CreateDrgAttachment, GetDrgAttachment, ListDrgAttachments, UpdateDrgAttachment, DeleteDrgAttachment, RemoveExportDrgRouteDistribution
# verifies(L2): oci/core: CreateLocalPeeringGateway, GetLocalPeeringGateway, ListLocalPeeringGateways, UpdateLocalPeeringGateway, DeleteLocalPeeringGateway, ConnectLocalPeeringGateways
# verifies(L2): oci/core: CreateRemotePeeringConnection, GetRemotePeeringConnection, ListRemotePeeringConnections, UpdateRemotePeeringConnection, DeleteRemotePeeringConnection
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


def vcn(net, comp, cidr, name):
    return net.create_vcn(M.CreateVcnDetails(compartment_id=comp, cidr_block=cidr, display_name=name)).data


def not_found(call, *args):
    with pytest.raises(oci.exceptions.ServiceError) as e:
        call(*args)
    assert e.value.status == 404


def test_drg_and_attachments(net, comp):
    d = net.create_drg(M.CreateDrgDetails(compartment_id=comp, display_name="hub")).data
    assert d.id.startswith("ocid1.drg.") and d.lifecycle_state == "AVAILABLE"
    assert d.default_drg_route_tables.vcn
    assert [x.id for x in net.list_drgs(comp).data] == [d.id]
    net.update_drg(d.id, M.UpdateDrgDetails(display_name="hub2"))
    assert net.get_drg(d.id).data.display_name == "hub2"
    assert net.get_drg_redundancy_status(d.id).data.id == d.id

    v = vcn(net, comp, "10.0.0.0/16", "v")
    a = net.create_drg_attachment(M.CreateDrgAttachmentDetails(
        drg_id=d.id, display_name="att", network_details=M.DrgAttachmentNetworkCreateDetails(id=v.id, type="VCN"))).data
    assert a.id.startswith("ocid1.drgattachment.") and a.drg_id == d.id and a.network_details.id == v.id
    assert [x.id for x in net.list_drg_attachments(comp, drg_id=d.id).data] == [a.id]
    net.update_drg_attachment(a.id, M.UpdateDrgAttachmentDetails(display_name="att2"))
    assert net.get_drg_attachment(a.id).data.display_name == "att2"
    assert net.remove_export_drg_route_distribution(a.id).data.export_drg_route_distribution_id is None

    with pytest.raises(oci.exceptions.ServiceError) as e:
        net.delete_drg(d.id)
    assert e.value.status == 409
    net.delete_drg_attachment(a.id)
    not_found(net.get_drg_attachment, a.id)
    net.delete_drg(d.id)
    not_found(net.get_drg, d.id)


def test_local_peering(net, comp):
    a_vcn = vcn(net, comp, "10.1.0.0/16", "a")
    b_vcn = vcn(net, comp, "10.2.0.0/16", "b")
    a = net.create_local_peering_gateway(M.CreateLocalPeeringGatewayDetails(
        compartment_id=comp, vcn_id=a_vcn.id, display_name="lpg-a")).data
    b = net.create_local_peering_gateway(M.CreateLocalPeeringGatewayDetails(
        compartment_id=comp, vcn_id=b_vcn.id, display_name="lpg-b")).data
    assert a.id.startswith("ocid1.localpeeringgateway.") and a.peering_status == "NEW"
    assert sorted(x.display_name for x in net.list_local_peering_gateways(comp, vcn_id=a_vcn.id).data) == ["lpg-a"]
    net.update_local_peering_gateway(a.id, M.UpdateLocalPeeringGatewayDetails(display_name="lpg-a2"))
    assert net.get_local_peering_gateway(a.id).data.display_name == "lpg-a2"

    net.connect_local_peering_gateways(a.id, M.ConnectLocalPeeringGatewaysDetails(peer_id=b.id))
    pa = net.get_local_peering_gateway(a.id).data
    assert pa.peering_status == "PEERED" and pa.peer_id == b.id and pa.peer_advertised_cidr == "10.2.0.0/16"
    assert net.get_local_peering_gateway(b.id).data.peer_id == a.id

    net.delete_local_peering_gateway(b.id)
    not_found(net.get_local_peering_gateway, b.id)
    assert net.get_local_peering_gateway(a.id).data.peering_status == "REVOKED"
    net.delete_local_peering_gateway(a.id)
    not_found(net.get_local_peering_gateway, a.id)


def test_remote_peering_connection(net, comp):
    d = net.create_drg(M.CreateDrgDetails(compartment_id=comp)).data
    r = net.create_remote_peering_connection(M.CreateRemotePeeringConnectionDetails(
        compartment_id=comp, drg_id=d.id, display_name="rpc")).data
    assert r.id.startswith("ocid1.remotepeeringconnection.") and r.drg_id == d.id and r.peering_status == "NEW"
    assert [x.id for x in net.list_remote_peering_connections(comp).data] == [r.id]
    net.update_remote_peering_connection(r.id, M.UpdateRemotePeeringConnectionDetails(display_name="rpc2"))
    assert net.get_remote_peering_connection(r.id).data.display_name == "rpc2"
    with pytest.raises(oci.exceptions.ServiceError) as e:
        net.delete_drg(d.id)
    assert e.value.status == 409
    net.delete_remote_peering_connection(r.id)
    not_found(net.get_remote_peering_connection, r.id)
    net.delete_drg(d.id)
