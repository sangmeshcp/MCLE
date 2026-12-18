# verifies(L2): gcp/compute: networks.insert, networks.get, networks.list, networks.patch, networks.delete
# verifies(L2): gcp/compute: subnetworks.insert, subnetworks.get, subnetworks.list, subnetworks.patch, subnetworks.delete
# verifies(L2): gcp/compute: subnetworks.expandIpCidrRange, subnetworks.setPrivateIpGoogleAccess
# verifies(L2): gcp/compute: firewalls.insert, firewalls.get, firewalls.list, firewalls.patch, firewalls.update, firewalls.delete
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1

P = "cnet"
R = "us-central1"


def mk(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def nets(mcle):
    return mk(compute_v1.NetworksClient, mcle)


@pytest.fixture
def subs(mcle):
    return mk(compute_v1.SubnetworksClient, mcle)


@pytest.fixture
def fws(mcle):
    return mk(compute_v1.FirewallsClient, mcle)


def test_network_lifecycle(nets):
    op = nets.insert(project=P, network_resource=compute_v1.Network(name="vpc-a", auto_create_subnetworks=False))
    op.result()
    assert op.done() and not op.error_code
    n = nets.get(project=P, network="vpc-a")
    assert n.name == "vpc-a" and n.kind == "compute#network" and n.id
    assert n.auto_create_subnetworks is False
    assert n.self_link.endswith(f"/projects/{P}/global/networks/vpc-a")
    assert n.routing_config.routing_mode == "REGIONAL" and n.mtu == 1460
    assert n.creation_timestamp

    nets.insert(project=P, network_resource=compute_v1.Network(name="vpc-b")).result()
    assert nets.get(project=P, network="vpc-b").auto_create_subnetworks is True
    assert sorted(x.name for x in nets.list(project=P)) == ["vpc-a", "vpc-b"]
    assert list(nets.list(project="cnet-empty")) == []

    with pytest.raises(ex.Conflict):
        nets.insert(project=P, network_resource=compute_v1.Network(name="vpc-a"))
    with pytest.raises(ex.NotFound):
        nets.get(project=P, network="missing")
    with pytest.raises(ex.BadRequest):
        nets.insert(project=P, network_resource=compute_v1.Network(name="Bad_Name"))
    with pytest.raises(ex.BadRequest):
        nets.insert(project=P, network_resource=compute_v1.Network())

    nets.patch(project=P, network="vpc-a", network_resource=compute_v1.Network(
        routing_config=compute_v1.NetworkRoutingConfig(routing_mode="GLOBAL"))).result()
    got = nets.get(project=P, network="vpc-a")
    assert got.routing_config.routing_mode == "GLOBAL" and got.mtu == 1460
    with pytest.raises(ex.NotFound):
        nets.patch(project=P, network="missing", network_resource=compute_v1.Network(mtu=1500))

    nets.delete(project=P, network="vpc-b").result()
    with pytest.raises(ex.NotFound):
        nets.get(project=P, network="vpc-b")
    with pytest.raises(ex.NotFound):
        nets.delete(project=P, network="vpc-b")
    assert [x.name for x in nets.list(project=P)] == ["vpc-a"]


def test_subnetwork_lifecycle(nets, subs):
    nets.insert(project=P, network_resource=compute_v1.Network(name="sn-vpc", auto_create_subnetworks=False)).result()
    subs.insert(project=P, region=R, subnetwork_resource=compute_v1.Subnetwork(
        name="sub-1", network=f"projects/{P}/global/networks/sn-vpc", ip_cidr_range="10.10.0.0/24")).result()
    s = subs.get(project=P, region=R, subnetwork="sub-1")
    assert s.ip_cidr_range == "10.10.0.0/24" and s.gateway_address == "10.10.0.1"
    assert s.network.endswith("/global/networks/sn-vpc") and s.region.endswith(f"/regions/{R}")
    assert s.private_ip_google_access is False and s.purpose == "PRIVATE"
    assert [x.name for x in subs.list(project=P, region=R)] == ["sub-1"]
    assert list(subs.list(project=P, region="europe-west1")) == []
    assert any(u.endswith("/subnetworks/sub-1") for u in nets.get(project=P, network="sn-vpc").subnetworks)

    with pytest.raises(ex.Conflict):
        subs.insert(project=P, region=R, subnetwork_resource=compute_v1.Subnetwork(
            name="sub-1", network=f"projects/{P}/global/networks/sn-vpc", ip_cidr_range="10.11.0.0/24"))
    with pytest.raises(ex.NotFound):
        subs.get(project=P, region=R, subnetwork="missing")
    with pytest.raises(ex.BadRequest):
        subs.insert(project=P, region=R, subnetwork_resource=compute_v1.Subnetwork(
            name="sub-bad", network=f"projects/{P}/global/networks/sn-vpc", ip_cidr_range="not-a-cidr"))
    with pytest.raises(ex.BadRequest):
        subs.insert(project=P, region=R, subnetwork_resource=compute_v1.Subnetwork(
            name="sub-nocidr", network=f"projects/{P}/global/networks/sn-vpc"))
    with pytest.raises(ex.NotFound):
        subs.insert(project=P, region=R, subnetwork_resource=compute_v1.Subnetwork(
            name="sub-nonet", network=f"projects/{P}/global/networks/nope", ip_cidr_range="10.12.0.0/24"))

    subs.set_private_ip_google_access(
        project=P, region=R, subnetwork="sub-1",
        subnetworks_set_private_ip_google_access_request_resource=compute_v1.SubnetworksSetPrivateIpGoogleAccessRequest(
            private_ip_google_access=True)).result()
    assert subs.get(project=P, region=R, subnetwork="sub-1").private_ip_google_access is True

    subs.expand_ip_cidr_range(
        project=P, region=R, subnetwork="sub-1",
        subnetworks_expand_ip_cidr_range_request_resource=compute_v1.SubnetworksExpandIpCidrRangeRequest(
            ip_cidr_range="10.10.0.0/20")).result()
    assert subs.get(project=P, region=R, subnetwork="sub-1").ip_cidr_range == "10.10.0.0/20"
    with pytest.raises(ex.BadRequest):
        subs.expand_ip_cidr_range(
            project=P, region=R, subnetwork="sub-1",
            subnetworks_expand_ip_cidr_range_request_resource=compute_v1.SubnetworksExpandIpCidrRangeRequest(
                ip_cidr_range="10.10.0.0/28"))
    with pytest.raises(ex.NotFound):
        subs.set_private_ip_google_access(
            project=P, region=R, subnetwork="missing",
            subnetworks_set_private_ip_google_access_request_resource=compute_v1.SubnetworksSetPrivateIpGoogleAccessRequest(
                private_ip_google_access=True))

    subs.patch(project=P, region=R, subnetwork="sub-1", subnetwork_resource=compute_v1.Subnetwork(
        enable_flow_logs=True, fingerprint=subs.get(project=P, region=R, subnetwork="sub-1").fingerprint)).result()
    assert subs.get(project=P, region=R, subnetwork="sub-1").enable_flow_logs is True
    with pytest.raises(ex.NotFound):
        subs.patch(project=P, region=R, subnetwork="missing", subnetwork_resource=compute_v1.Subnetwork(enable_flow_logs=True))

    with pytest.raises(ex.BadRequest):
        nets.delete(project=P, network="sn-vpc")
    subs.delete(project=P, region=R, subnetwork="sub-1").result()
    with pytest.raises(ex.NotFound):
        subs.get(project=P, region=R, subnetwork="sub-1")
    with pytest.raises(ex.NotFound):
        subs.delete(project=P, region=R, subnetwork="sub-1")
    assert list(nets.get(project=P, network="sn-vpc").subnetworks) == []
    nets.delete(project=P, network="sn-vpc").result()


def test_firewall_lifecycle(fws):
    fw = compute_v1.Firewall(
        name="allow-ssh", network=f"projects/{P}/global/networks/default",
        allowed=[compute_v1.Allowed(I_p_protocol="tcp", ports=["22"])], source_ranges=["10.0.0.0/8"],
        target_tags=["ssh"])
    fws.insert(project=P, firewall_resource=fw).result()
    got = fws.get(project=P, firewall="allow-ssh")
    assert got.direction == "INGRESS" and got.priority == 1000 and got.disabled is False
    assert got.allowed[0].I_p_protocol == "tcp" and list(got.allowed[0].ports) == ["22"]
    assert list(got.source_ranges) == ["10.0.0.0/8"] and list(got.target_tags) == ["ssh"]
    assert got.network.endswith("/global/networks/default")

    fws.insert(project=P, firewall_resource=compute_v1.Firewall(
        name="deny-all-out", direction="EGRESS", priority=65000,
        denied=[compute_v1.Denied(I_p_protocol="all")], destination_ranges=["0.0.0.0/0"])).result()
    assert sorted(x.name for x in fws.list(project=P)) == ["allow-ssh", "deny-all-out"]
    assert list(fws.list(project="cnet-empty")) == []

    with pytest.raises(ex.Conflict):
        fws.insert(project=P, firewall_resource=fw)
    with pytest.raises(ex.NotFound):
        fws.get(project=P, firewall="missing")
    with pytest.raises(ex.BadRequest):
        fws.insert(project=P, firewall_resource=compute_v1.Firewall(name="BAD NAME"))
    with pytest.raises(ex.BadRequest):
        fws.insert(project=P, firewall_resource=compute_v1.Firewall(
            name="bad-prio", priority=70000, allowed=[compute_v1.Allowed(I_p_protocol="tcp")]))

    fws.patch(project=P, firewall="allow-ssh", firewall_resource=compute_v1.Firewall(
        source_ranges=["192.168.0.0/16"], disabled=True)).result()
    got = fws.get(project=P, firewall="allow-ssh")
    assert list(got.source_ranges) == ["192.168.0.0/16"] and got.disabled is True
    assert list(got.target_tags) == ["ssh"] and got.allowed[0].I_p_protocol == "tcp"

    fws.update(project=P, firewall="allow-ssh", firewall_resource=compute_v1.Firewall(
        name="allow-ssh", network=f"projects/{P}/global/networks/default",
        allowed=[compute_v1.Allowed(I_p_protocol="tcp", ports=["443"])], source_ranges=["0.0.0.0/0"])).result()
    got = fws.get(project=P, firewall="allow-ssh")
    assert list(got.allowed[0].ports) == ["443"] and list(got.source_ranges) == ["0.0.0.0/0"]
    assert list(got.target_tags) == [] and got.disabled is False
    assert got.priority == 1000 and got.direction == "INGRESS"
    with pytest.raises(ex.NotFound):
        fws.patch(project=P, firewall="missing", firewall_resource=compute_v1.Firewall(disabled=True))
    with pytest.raises(ex.NotFound):
        fws.update(project=P, firewall="missing", firewall_resource=compute_v1.Firewall(name="missing"))

    fws.delete(project=P, firewall="deny-all-out").result()
    with pytest.raises(ex.NotFound):
        fws.get(project=P, firewall="deny-all-out")
    with pytest.raises(ex.NotFound):
        fws.delete(project=P, firewall="deny-all-out")
    assert [x.name for x in fws.list(project=P)] == ["allow-ssh"]
