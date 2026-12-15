# verifies(L2): azure/privatedns: PrivateZones_CreateOrUpdate, PrivateZones_Get, PrivateZones_Update, PrivateZones_Delete, PrivateZones_List, PrivateZones_ListByResourceGroup
# verifies(L2): azure/privatedns: RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Update, RecordSets_Delete, RecordSets_ListByType, RecordSets_List
# verifies(L2): azure/privatedns: VirtualNetworkLinks_CreateOrUpdate, VirtualNetworkLinks_Get, VirtualNetworkLinks_Update, VirtualNetworkLinks_Delete, VirtualNetworkLinks_List
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.privatedns import PrivateDnsManagementClient
from azure.mgmt.privatedns.models import ARecord, MxRecord, PrivateZone, RecordSet, SubResource, VirtualNetworkLink
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
VNET = f"/subscriptions/{SUB}/resourceGroups/rg-pdns/providers/Microsoft.Network/virtualNetworks/vnet1"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def pdns(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        "rg-pdns", {"location": "eastus"})
    return PrivateDnsManagementClient(_UnusedCredential(), SUB, **kw)


def test_private_zones(pdns):
    zone = pdns.private_zones.begin_create_or_update("rg-pdns", "corp.test", PrivateZone(location="global", tags={"env": "t"})).result()
    assert zone.name == "corp.test" and zone.tags == {"env": "t"}
    assert pdns.private_zones.get("rg-pdns", "corp.test").name == "corp.test"
    assert pdns.private_zones.begin_update("rg-pdns", "corp.test", PrivateZone(tags={"env": "u"})).result().tags == {"env": "u"}
    assert [z.name for z in pdns.private_zones.list_by_resource_group("rg-pdns")] == ["corp.test"]
    assert "corp.test" in [z.name for z in pdns.private_zones.list()]

    pdns.private_zones.begin_delete("rg-pdns", "corp.test").result()
    with pytest.raises(ResourceNotFoundError):
        pdns.private_zones.get("rg-pdns", "corp.test")


def test_record_sets(pdns):
    pdns.private_zones.begin_create_or_update("rg-pdns", "rec.test", PrivateZone(location="global")).result()
    rs = pdns.record_sets.create_or_update("rg-pdns", "rec.test", "A", "web", RecordSet(
        ttl=60, a_records=[ARecord(ipv4_address="10.1.0.1")]))
    assert rs.name == "web" and rs.ttl == 60 and rs.fqdn == "web.rec.test."
    pdns.record_sets.create_or_update("rg-pdns", "rec.test", "MX", "mail", RecordSet(
        ttl=300, mx_records=[MxRecord(preference=10, exchange="mx.rec.test.")]))
    assert pdns.record_sets.get("rg-pdns", "rec.test", "A", "web").a_records[0].ipv4_address == "10.1.0.1"

    assert pdns.record_sets.update("rg-pdns", "rec.test", "A", "web", RecordSet(ttl=120)).ttl == 120
    assert pdns.record_sets.get("rg-pdns", "rec.test", "A", "web").ttl == 120

    assert {r.name for r in pdns.record_sets.list_by_type("rg-pdns", "rec.test", "A")} == {"web"}
    assert {"web", "mail", "@"} <= {r.name for r in pdns.record_sets.list("rg-pdns", "rec.test")}

    with pytest.raises(HttpResponseError):
        pdns.record_sets.delete("rg-pdns", "rec.test", "SOA", "@")
    assert pdns.record_sets.get("rg-pdns", "rec.test", "SOA", "@").soa_record

    pdns.record_sets.delete("rg-pdns", "rec.test", "A", "web")
    with pytest.raises(ResourceNotFoundError):
        pdns.record_sets.get("rg-pdns", "rec.test", "A", "web")


def test_virtual_network_links(pdns):
    pdns.private_zones.begin_create_or_update("rg-pdns", "link.test", PrivateZone(location="global")).result()
    link = pdns.virtual_network_links.begin_create_or_update("rg-pdns", "link.test", "l1", VirtualNetworkLink(
        location="global", virtual_network=SubResource(id=VNET), registration_enabled=False)).result()
    assert link.name == "l1" and link.virtual_network.id == VNET and link.registration_enabled is False
    assert pdns.virtual_network_links.get("rg-pdns", "link.test", "l1").virtual_network.id == VNET
    upd = pdns.virtual_network_links.begin_update("rg-pdns", "link.test", "l1", VirtualNetworkLink(tags={"a": "b"})).result()
    assert upd.tags == {"a": "b"}
    assert [x.name for x in pdns.virtual_network_links.list("rg-pdns", "link.test")] == ["l1"]

    pdns.virtual_network_links.begin_delete("rg-pdns", "link.test", "l1").result()
    with pytest.raises(ResourceNotFoundError):
        pdns.virtual_network_links.get("rg-pdns", "link.test", "l1")
