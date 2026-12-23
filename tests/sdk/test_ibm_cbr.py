# verifies(L2): ibm/cbr: create_zone, list_zones, get_zone, replace_zone, delete_zone
# verifies(L2): ibm/cbr: create_rule, list_rules, get_rule, replace_rule, delete_rule, get_account_settings
import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_platform_services import ResourceControllerV2
from ibm_platform_services.context_based_restrictions_v1 import ContextBasedRestrictionsV1

from conftest import start

ACCOUNT = "6d636c65000000000000000000000000"
OFFICE = "203.0.113.10"


def svc(cls, url, ip=None):
    s = cls(authenticator=IAMAuthenticator("admin-key", url=url))
    s.set_service_url(url)
    if ip:
        s.set_default_headers({"X-Forwarded-For": ip})
    return s


@pytest.fixture(scope="module")
def url():
    yield from start()


def addresses(*items):
    return [{"type": t, "value": v} for t, v in items]


def test_zones_and_rules(url):
    cbr = svc(ContextBasedRestrictionsV1, url)
    resp = cbr.create_zone(name="office", account_id=ACCOUNT, description="HQ",
                           addresses=addresses(("ipAddress", OFFICE), ("subnet", "10.0.0.0/8")),
                           excluded=addresses(("ipAddress", "10.9.9.9")))
    zone = resp.get_result()
    assert resp.get_status_code() == 201 and resp.get_headers()["ETag"]
    assert zone["address_count"] == 2 and zone["excluded_count"] == 1 and zone["crn"].endswith(f"::zone:{zone['id']}")
    with pytest.raises(ApiException) as e:
        cbr.create_zone(name="bad", account_id=ACCOUNT, addresses=addresses(("ipAddress", "300.1.1.1")))
    assert e.value.status_code == 400
    got = cbr.get_zone(zone_id=zone["id"])
    listed = cbr.list_zones(account_id=ACCOUNT).get_result()
    assert listed["count"] == 1 and listed["zones"][0]["addresses_preview"][0]["value"] == OFFICE
    with pytest.raises(ApiException) as e:
        cbr.replace_zone(zone_id=zone["id"], if_match='W/"stale"', name="office", account_id=ACCOUNT,
                         addresses=addresses(("ipAddress", OFFICE)))
    assert e.value.status_code == 412
    replaced = cbr.replace_zone(zone_id=zone["id"], if_match=got.get_headers()["ETag"], name="office",
                                account_id=ACCOUNT, description="HQ v2",
                                addresses=addresses(("ipAddress", OFFICE), ("ipRange", "198.51.100.1-198.51.100.20")))
    assert replaced.get_result()["description"] == "HQ v2" and replaced.get_result()["excluded_count"] == 0

    rule = cbr.create_rule(
        description="RC from the office only",
        contexts=[{"attributes": [{"name": "networkZoneId", "value": zone["id"]}]}],
        resources=[{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                   {"name": "serviceName", "value": "resource-controller"}]}],
        enforcement_mode="report").get_result()
    assert rule["enforcement_mode"] == "report" and rule["crn"].endswith(f"::rule:{rule['id']}")
    assert [r["id"] for r in cbr.list_rules(account_id=ACCOUNT, service_name="resource-controller").get_result()["rules"]] == [rule["id"]]
    assert cbr.list_rules(account_id=ACCOUNT, service_name="kms").get_result()["count"] == 0
    assert cbr.list_rules(account_id=ACCOUNT, zone_id=zone["id"]).get_result()["count"] == 1
    settings = cbr.get_account_settings(account_id=ACCOUNT).get_result()
    assert settings["current_rule_count"] == 1 and settings["current_zone_count"] == 1

    explain = lambda r: requests.get(f"{url}/_mcle/iam/explain",
                                     params={"request_id": r.get_headers()["x-request-id"]}).json()["outcome"]
    home = svc(ResourceControllerV2, url, "192.0.2.50")
    assert explain(home.list_resource_instances())["label"] == "allow"  # report mode doesn't block

    current = cbr.get_rule(rule_id=rule["id"])
    cbr.replace_rule(rule_id=rule["id"], if_match=current.get_headers()["ETag"], description=rule["description"],
                     contexts=rule["contexts"], resources=rule["resources"], enforcement_mode="enabled")
    assert cbr.get_rule(rule_id=rule["id"]).get_result()["enforcement_mode"] == "enabled"
    denied = explain(home.list_resource_instances())
    assert denied["label"] == "would-deny" and "192.0.2.50" in denied["decision"]["reason"]
    for ip in [OFFICE, "198.51.100.7"]:
        assert explain(svc(ResourceControllerV2, url, ip).list_resource_instances())["label"] == "allow"

    requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"})
    try:
        with pytest.raises(ApiException) as e:
            home.list_resource_instances()
        svc(ResourceControllerV2, url, OFFICE).list_resource_instances()
    finally:
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"})
    assert e.value.status_code == 403

    with pytest.raises(ApiException) as e:
        cbr.delete_zone(zone_id=zone["id"])
    assert e.value.status_code == 409
    assert cbr.delete_rule(rule_id=rule["id"]).get_status_code() == 204
    assert cbr.delete_zone(zone_id=zone["id"]).get_status_code() == 204
    with pytest.raises(ApiException) as e:
        cbr.get_zone(zone_id=zone["id"])
    assert e.value.status_code == 404


def test_a_context_that_cannot_be_judged_admits_nothing():
    """The restriction stays in force where a context also asks for something MCLE cannot see."""
    server = start()
    url = next(server)
    try:
        cbr = svc(ContextBasedRestrictionsV1, url)
        zone = cbr.create_zone(name="office", account_id=ACCOUNT,
                               addresses=addresses(("ipAddress", OFFICE))).get_result()
        cbr.create_rule(
            contexts=[{"attributes": [{"name": "networkZoneId", "value": zone["id"]},
                                      {"name": "mfa", "value": "LEVEL1"}]}],
            resources=[{"attributes": [{"name": "accountId", "value": ACCOUNT},
                                       {"name": "serviceName", "value": "resource-controller"}]}],
            enforcement_mode="enabled")
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"})
        with pytest.raises(ApiException) as e:
            svc(ResourceControllerV2, url, OFFICE).list_resource_instances()
        assert e.value.status_code == 403
    finally:
        next(server, None)
