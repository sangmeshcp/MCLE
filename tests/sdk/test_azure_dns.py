# verifies(L2): azure/dns: Zones_CreateOrUpdate, Zones_Get, Zones_Update, Zones_Delete, Zones_List, Zones_ListByResourceGroup
# verifies(L2): azure/dns: RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Update, RecordSets_Delete
# verifies(L2): azure/dns: RecordSets_ListByType, RecordSets_ListByDnsZone, RecordSets_ListAllByDnsZone
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.dns import DnsManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def dns(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        "rg-dns", {"location": "eastus"})
    return DnsManagementClient(_UnusedCredential(), SUB, **kw)


def test_zones_and_record_sets(dns):
    zone = dns.zones.create_or_update("rg-dns", "sdk.test", {"location": "global", "tags": {"env": "t"}})
    assert zone.name == "sdk.test" and zone.zone_type == "Public"
    assert zone.name_servers
    assert dns.zones.get("rg-dns", "sdk.test").tags == {"env": "t"}
    assert dns.zones.update("rg-dns", "sdk.test", {"tags": {"env": "u"}}).tags == {"env": "u"}
    assert [z.name for z in dns.zones.list_by_resource_group("rg-dns")] == ["sdk.test"]
    assert "sdk.test" in [z.name for z in dns.zones.list()]

    rs = dns.record_sets.create_or_update("rg-dns", "sdk.test", "web", "A", {
        "ttl": 60, "a_records": [{"ipv4_address": "10.1.0.1"}]})
    assert rs.name == "web" and rs.ttl == 60 and rs.a_records[0].ipv4_address == "10.1.0.1"
    dns.record_sets.create_or_update("rg-dns", "sdk.test", "mail", "MX", {
        "ttl": 300, "mx_records": [{"preference": 10, "exchange": "mx.sdk.test."}]})
    assert dns.record_sets.get("rg-dns", "sdk.test", "web", "A").a_records[0].ipv4_address == "10.1.0.1"

    upd = dns.record_sets.update("rg-dns", "sdk.test", "web", "A", {"ttl": 120})
    assert upd.ttl == 120
    assert dns.record_sets.get("rg-dns", "sdk.test", "web", "A").ttl == 120

    assert {r.name for r in dns.record_sets.list_by_type("rg-dns", "sdk.test", "A")} == {"web"}
    names = {r.name for r in dns.record_sets.list_by_dns_zone("rg-dns", "sdk.test")}
    assert {"web", "mail"} <= names
    assert {"web", "mail"} <= {r.name for r in dns.record_sets.list_all_by_dns_zone("rg-dns", "sdk.test")}

    with pytest.raises(HttpResponseError):
        dns.record_sets.delete("rg-dns", "sdk.test", "@", "SOA")
    assert dns.record_sets.get("rg-dns", "sdk.test", "@", "SOA").soa_record

    dns.record_sets.delete("rg-dns", "sdk.test", "web", "A")
    with pytest.raises(ResourceNotFoundError):
        dns.record_sets.get("rg-dns", "sdk.test", "web", "A")
    dns.zones.begin_delete("rg-dns", "sdk.test").result()
    with pytest.raises(ResourceNotFoundError):
        dns.zones.get("rg-dns", "sdk.test")
