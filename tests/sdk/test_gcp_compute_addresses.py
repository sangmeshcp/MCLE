# verifies(L2): gcp/compute: addresses.insert, addresses.get, addresses.list, addresses.setLabels, addresses.delete
# verifies(L2): gcp/compute: globalAddresses.insert, globalAddresses.get, globalAddresses.list, globalAddresses.setLabels, globalAddresses.delete
# verifies(L2): gcp/compute: routers.insert, routers.get, routers.list, routers.patch, routers.update, routers.delete, routers.getRouterStatus
import pytest
from google.api_core import exceptions as ex
from google.api_core.client_options import ClientOptions
from google.auth.credentials import AnonymousCredentials
from google.cloud import compute_v1

P = "caddr"
R = "us-central1"


def mk(cls, url):
    return cls(transport="rest", credentials=AnonymousCredentials(), client_options=ClientOptions(api_endpoint=url))


@pytest.fixture
def addrs(mcle):
    return mk(compute_v1.AddressesClient, mcle)


@pytest.fixture
def gaddrs(mcle):
    return mk(compute_v1.GlobalAddressesClient, mcle)


@pytest.fixture
def routers(mcle):
    return mk(compute_v1.RoutersClient, mcle)


def test_regional_address_lifecycle(addrs):
    addrs.insert(project=P, region=R, address_resource=compute_v1.Address(name="ext-1")).result()
    a = addrs.get(project=P, region=R, address="ext-1")
    assert a.address_type == "EXTERNAL" and a.status == "RESERVED" and a.address and a.network_tier == "PREMIUM"
    assert a.region.endswith(f"/regions/{R}") and a.ip_version == "IPV4"

    addrs.insert(project=P, region=R, address_resource=compute_v1.Address(
        name="int-1", address_type="INTERNAL", labels={"env": "dev"})).result()
    i = addrs.get(project=P, region=R, address="int-1")
    assert i.address_type == "INTERNAL" and i.address.startswith("10.") and i.labels["env"] == "dev"
    assert sorted(x.name for x in addrs.list(project=P, region=R)) == ["ext-1", "int-1"]
    assert list(addrs.list(project=P, region="europe-west1")) == []

    with pytest.raises(ex.Conflict):
        addrs.insert(project=P, region=R, address_resource=compute_v1.Address(name="ext-1"))
    with pytest.raises(ex.NotFound):
        addrs.get(project=P, region=R, address="missing")
    with pytest.raises(ex.BadRequest):
        addrs.insert(project=P, region=R, address_resource=compute_v1.Address(name="Bad_Name"))

    addrs.set_labels(project=P, region=R, resource="ext-1", region_set_labels_request_resource=compute_v1.RegionSetLabelsRequest(
        labels={"team": "net"}, label_fingerprint=a.label_fingerprint)).result()
    got = addrs.get(project=P, region=R, address="ext-1")
    assert dict(got.labels) == {"team": "net"} and got.label_fingerprint != a.label_fingerprint
    with pytest.raises(ex.NotFound):
        addrs.set_labels(project=P, region=R, resource="missing", region_set_labels_request_resource=compute_v1.RegionSetLabelsRequest(
            labels={"a": "b"}, label_fingerprint="x"))

    addrs.delete(project=P, region=R, address="int-1").result()
    with pytest.raises(ex.NotFound):
        addrs.get(project=P, region=R, address="int-1")
    with pytest.raises(ex.NotFound):
        addrs.delete(project=P, region=R, address="int-1")
    assert [x.name for x in addrs.list(project=P, region=R)] == ["ext-1"]


def test_global_address_lifecycle(gaddrs):
    gaddrs.insert(project=P, address_resource=compute_v1.Address(name="g-ext")).result()
    g = gaddrs.get(project=P, address="g-ext")
    assert g.address_type == "EXTERNAL" and g.status == "RESERVED" and g.address
    assert g.self_link.endswith(f"/projects/{P}/global/addresses/g-ext")

    gaddrs.insert(project=P, address_resource=compute_v1.Address(
        name="g-peer", address_type="INTERNAL", purpose="VPC_PEERING", prefix_length=16,
        network=f"projects/{P}/global/networks/default")).result()
    peer = gaddrs.get(project=P, address="g-peer")
    assert peer.purpose == "VPC_PEERING" and peer.address_type == "INTERNAL" and peer.prefix_length == 16
    assert sorted(x.name for x in gaddrs.list(project=P)) == ["g-ext", "g-peer"]
    assert list(gaddrs.list(project="caddr-empty")) == []

    with pytest.raises(ex.Conflict):
        gaddrs.insert(project=P, address_resource=compute_v1.Address(name="g-ext"))
    with pytest.raises(ex.NotFound):
        gaddrs.get(project=P, address="missing")
    with pytest.raises(ex.BadRequest):
        gaddrs.insert(project=P, address_resource=compute_v1.Address(name="Bad_Name"))

    gaddrs.set_labels(project=P, resource="g-ext", global_set_labels_request_resource=compute_v1.GlobalSetLabelsRequest(
        labels={"k": "v"}, label_fingerprint=g.label_fingerprint)).result()
    assert dict(gaddrs.get(project=P, address="g-ext").labels) == {"k": "v"}
    with pytest.raises(ex.NotFound):
        gaddrs.set_labels(project=P, resource="missing", global_set_labels_request_resource=compute_v1.GlobalSetLabelsRequest(
            labels={"k": "v"}, label_fingerprint="x"))

    gaddrs.delete(project=P, address="g-peer").result()
    with pytest.raises(ex.NotFound):
        gaddrs.get(project=P, address="g-peer")
    with pytest.raises(ex.NotFound):
        gaddrs.delete(project=P, address="g-peer")
    assert [x.name for x in gaddrs.list(project=P)] == ["g-ext"]


def test_router_lifecycle(routers):
    net = f"projects/{P}/global/networks/default"
    routers.insert(project=P, region=R, router_resource=compute_v1.Router(
        name="rtr-1", network=net, bgp=compute_v1.RouterBgp(asn=64514),
        nats=[compute_v1.RouterNat(name="nat-1", nat_ip_allocate_option="AUTO_ONLY",
                                   source_subnetwork_ip_ranges_to_nat="ALL_SUBNETWORKS_ALL_IP_RANGES")])).result()
    r = routers.get(project=P, region=R, router="rtr-1")
    assert r.name == "rtr-1" and r.bgp.asn == 64514 and r.network.endswith("/global/networks/default")
    assert r.region.endswith(f"/regions/{R}") and [n.name for n in r.nats] == ["nat-1"]
    assert [x.name for x in routers.list(project=P, region=R)] == ["rtr-1"]
    assert list(routers.list(project=P, region="europe-west1")) == []

    with pytest.raises(ex.Conflict):
        routers.insert(project=P, region=R, router_resource=compute_v1.Router(name="rtr-1", network=net))
    with pytest.raises(ex.NotFound):
        routers.get(project=P, region=R, router="missing")
    with pytest.raises(ex.BadRequest):
        routers.insert(project=P, region=R, router_resource=compute_v1.Router(name="Bad_Name", network=net))
    with pytest.raises(ex.BadRequest):
        routers.insert(project=P, region=R, router_resource=compute_v1.Router(name="no-net"))

    routers.patch(project=P, region=R, router="rtr-1", router_resource=compute_v1.Router(
        description="edge router")).result()
    got = routers.get(project=P, region=R, router="rtr-1")
    assert got.description == "edge router" and got.bgp.asn == 64514

    routers.update(project=P, region=R, router="rtr-1", router_resource=compute_v1.Router(
        name="rtr-1", network=net, bgp=compute_v1.RouterBgp(asn=64600))).result()
    got = routers.get(project=P, region=R, router="rtr-1")
    assert got.bgp.asn == 64600 and list(got.nats) == []
    with pytest.raises(ex.NotFound):
        routers.patch(project=P, region=R, router="missing", router_resource=compute_v1.Router(description="x"))
    with pytest.raises(ex.NotFound):
        routers.update(project=P, region=R, router="missing", router_resource=compute_v1.Router(name="missing", network=net))

    st = routers.get_router_status(project=P, region=R, router="rtr-1")
    assert st.result.network.endswith("/global/networks/default")
    with pytest.raises(ex.NotFound):
        routers.get_router_status(project=P, region=R, router="missing")

    routers.delete(project=P, region=R, router="rtr-1").result()
    with pytest.raises(ex.NotFound):
        routers.get(project=P, region=R, router="rtr-1")
    with pytest.raises(ex.NotFound):
        routers.delete(project=P, region=R, router="rtr-1")
    assert list(routers.list(project=P, region=R)) == []
