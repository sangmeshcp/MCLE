# verifies(L2): ibm/cis: create_zone, get_zone, list_zones, update_zone, delete_zone, zone_activation_check
# verifies(L2): ibm/cis: create_dns_record, get_dns_record, list_all_dns_records, update_dns_record, delete_dns_record
import pytest
import requests
from ibm_cloud_networking_services import DnsRecordsV1, ZonesV1
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2

from conftest import start
from test_dns_server import dns_port, query, values
from test_ibm_iam_resources import bearer, ok

HOST = {"Host": "api.cis.cloud.ibm.com"}
ACCOUNT = "6d636c65000000000000000000000000"


def instance(url, name, auth):
    rc = ResourceControllerV2(authenticator=auth)
    rc.set_service_url(url)
    return rc.create_resource_instance(name=name, target="global", resource_group="rg-cis",
                                       resource_plan_id="internet-svcs-standard-next").get_result()["crn"]


def sdk(cls, url, auth, **kw):
    client = cls(authenticator=auth, **kw)
    client.set_service_url(url)
    client.set_default_headers(HOST)
    return client


def status(fn, *a, **kw):
    with pytest.raises(ApiException) as e:
        fn(*a, **kw)
    return e.value.status_code


def test_zones_and_records_resolve(mcle):
    auth = IAMAuthenticator("any-api-key", url=mcle)
    crn = instance(mcle, "cis", auth)
    zones = sdk(ZonesV1, mcle, auth, crn=crn)
    assert status(zones.create_zone, name="nodot") == 400
    zone = zones.create_zone(name="cis-shop.test").get_result()["result"]
    assert zone["status"] == "pending" and zone["name_servers"] and not zone["paused"]
    assert status(zones.create_zone, name="cis-shop.test") == 409
    assert zones.get_zone(zone["id"]).get_result()["result"]["name"] == "cis-shop.test"
    assert zones.list_zones().get_result()["result_info"]["total_count"] == 1
    assert zones.update_zone(zone["id"], paused=True).get_result()["result"]["paused"]
    assert zones.zone_activation_check(zone["id"]).get_result()["result"]["id"] == zone["id"]
    assert status(zones.zone_activation_check, "no-such-zone") == 404

    records = sdk(DnsRecordsV1, mcle, auth, crn=crn, zone_identifier=zone["id"])
    assert status(records.create_dns_record, type="A", name="www", content="nope") == 400
    assert status(records.create_dns_record, type="TXT", name="t", content="x", proxied=True) == 400
    a = records.create_dns_record(type="A", name="www", content="10.1.2.3", ttl=120).get_result()["result"]
    assert a["name"] == "www.cis-shop.test" and a["zone_id"] == zone["id"] and a["proxiable"]
    mx = records.create_dns_record(type="MX", name="@", content="mail.cis-shop.test", priority=5).get_result()["result"]
    assert mx["name"] == "cis-shop.test" and mx["ttl"] == 1
    records.create_dns_record(type="SRV", data={"service": "_sip", "proto": "_udp", "name": "voip", "priority": 1,
                                                "weight": 2, "port": 5060, "target": "www.cis-shop.test"})
    assert status(records.create_dns_record, type="CNAME", name="www", content="x.test") == 409

    port = dns_port(mcle)
    assert values(port, "www.cis-shop.test") == ["10.1.2.3"]
    assert values(port, "cis-shop.test", "MX") == ["5 mail.cis-shop.test."]
    assert len(values(port, "_sip._udp.voip.cis-shop.test", "SRV")) == 1

    up = records.update_dns_record(a["id"], type="A", name="www", content="10.9.9.9").get_result()["result"]
    assert up["content"] == "10.9.9.9" and up["created_on"] == a["created_on"]
    assert records.get_dns_record(a["id"]).get_result()["result"]["content"] == "10.9.9.9"
    assert values(port, "www.cis-shop.test") == ["10.9.9.9"]
    listed = records.list_all_dns_records(type="A").get_result()["result"]
    assert [r["id"] for r in listed] == [a["id"]]
    records.delete_dns_record(a["id"])
    assert status(records.get_dns_record, a["id"]) == 404
    assert query(port, "www.cis-shop.test")[1] == []

    # Another instance neither sees the zone nor reaches it by id.
    other = sdk(ZonesV1, mcle, auth, crn=instance(mcle, "cis-other", auth))
    assert other.list_zones().get_result()["result"] == []
    assert status(other.get_zone, zone["id"]) == 404
    zones.delete_zone(zone["id"])
    assert status(zones.get_zone, zone["id"]) == 404
    assert query(port, "cis-shop.test", "MX")[1] == []


def grant(url, admin, iam_id, service, role):
    ok(requests.post(f"{url}/v1/policies", headers={**admin, "Host": "iam.cloud.ibm.com"}, json={
        "type": "access", "subjects": [{"attributes": [{"name": "iam_id", "value": iam_id}]}],
        "roles": [{"role_id": f"crn:v1:bluemix:public:iam::::serviceRole:{role}"}],
        "resources": [{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                      {"name": "serviceName", "value": service}]}]}))


def test_iam_is_enforced():
    server = start()
    url = next(server)
    try:
        admin = bearer(url, "admin-key")
        crn = instance(url, "cis", IAMAuthenticator("admin-key", url=url))
        def caller(name):
            sid = ok(requests.post(f"{url}/v1/serviceids/", headers=admin, json={
                "account_id": ACCOUNT, "name": name})).json()
            key = ok(requests.post(f"{url}/v1/apikeys", headers=admin, json={
                "name": name, "iam_id": sid["iam_id"], "account_id": ACCOUNT})).json()["apikey"]
            return sid["iam_id"], IAMAuthenticator(key, url=url)

        (stranger_id, stranger), (reader_id, reader) = caller("stranger"), caller("reader")
        zone = sdk(ZonesV1, url, IAMAuthenticator("admin-key", url=url), crn=crn).create_zone(
            name="locked.test").get_result()["result"]
        # The stranger's only policy is on another service.
        grant(url, admin, stranger_id, "kms", "Manager")
        grant(url, admin, reader_id, "internet-svcs", "Reader")
        ok(requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}))
        zones = sdk(ZonesV1, url, stranger, crn=crn)
        records = sdk(DnsRecordsV1, url, stranger, crn=crn, zone_identifier=zone["id"])
        assert status(zones.list_zones) == 403
        assert status(zones.create_zone, name="more.test") == 403
        assert status(zones.delete_zone, zone["id"]) == 403
        assert status(records.create_dns_record, type="A", name="www", content="10.0.0.1") == 403
        assert status(records.list_all_dns_records) == 403
        zones = sdk(ZonesV1, url, reader, crn=crn)
        records = sdk(DnsRecordsV1, url, reader, crn=crn, zone_identifier=zone["id"])
        assert zones.get_zone(zone["id"]).get_result()["result"]["name"] == "locked.test"
        assert records.list_all_dns_records().get_result()["result"] == []
        assert status(zones.delete_zone, zone["id"]) == 403
        assert status(records.create_dns_record, type="A", name="www", content="10.0.0.1") == 403
    finally:
        next(server, None)
