# verifies(L2): azure/cdn: Profiles_Create, Profiles_Get, Profiles_Update, Profiles_Delete, Profiles_List, Profiles_ListByResourceGroup
# verifies(L2): azure/cdn: AFDEndpoints_Create, AFDEndpoints_Get, AFDEndpoints_Update, AFDEndpoints_Delete, AFDEndpoints_ListByProfile, AFDEndpoints_PurgeContent
# verifies(L2): azure/cdn: AFDOriginGroups_Create, AFDOriginGroups_Get, AFDOriginGroups_Update, AFDOriginGroups_Delete, AFDOriginGroups_ListByProfile
# verifies(L2): azure/cdn: AFDOrigins_Create, AFDOrigins_Get, AFDOrigins_Update, AFDOrigins_Delete, AFDOrigins_ListByOriginGroup
# verifies(L2): azure/cdn: Routes_Create, Routes_Get, Routes_Update, Routes_Delete, Routes_ListByEndpoint
# verifies(L2): azure/cdn: RuleSets_Create, RuleSets_Get, RuleSets_Delete, RuleSets_ListByProfile
# verifies(L2): azure/cdn: Rules_Create, Rules_Get, Rules_Update, Rules_Delete, Rules_ListByRuleSet
# verifies(L2): azure/cdn: AFDCustomDomains_Create, AFDCustomDomains_Get, AFDCustomDomains_Update, AFDCustomDomains_Delete, AFDCustomDomains_ListByProfile, AFDCustomDomains_RefreshValidationToken
"""Front Door Standard/Premium over the ARM API (azure-mgmt-cdn is not installed): defaults,
references between children and what may be deleted."""
import uuid

import pytest
import requests

SUB = "00000000-0000-0000-0000-000000000000"
API = {"api-version": "2025-04-15"}


class Arm:
    def __init__(self, base, group):
        self.base, self.group = base, group
        self.root = f"/subscriptions/{SUB}/resourceGroups/{group}/providers/Microsoft.Cdn/profiles"
        self.headers = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}

    def call(self, method, path, body=None, expect=(200, 201)):
        url = path if path.startswith("/subscriptions") else f"{self.root}/{path}".rstrip("/")
        answer = requests.request(method, self.base + url, params=API, headers=self.headers, json=body)
        assert answer.status_code in expect, (method, path, answer.status_code, answer.text)
        return answer.json() if answer.content else None

    def put(self, path, properties=None, **extra):
        return self.call("PUT", path, {"properties": properties or {}, **extra})

    def get(self, path):
        return self.call("GET", path)

    def names(self, path):
        return sorted(r["name"] for r in self.get(path)["value"])

    def refused(self, method, path, body=None, code="BadRequest", status=400):
        error = self.call(method, path, body, expect=(status,))["error"]
        assert error["code"] == code, error


@pytest.fixture
def arm(mcle):
    made = Arm(mcle, f"rg-afd-{uuid.uuid4().hex[:8]}")
    made.call("PUT", f"/subscriptions/{SUB}/resourceGroups/{made.group}", {"location": "eastus"})
    return made


def profile(arm, name="fd"):
    return arm.put(name, location="Global", sku={"name": "Standard_AzureFrontDoor"})


def ref(resource):
    return {"id": resource["id"]}


def test_delivery_chain(arm):
    made = profile(arm)
    assert made["kind"] == "frontdoor" and made["properties"]["resourceState"] == "Active"
    assert made["properties"]["originResponseTimeoutSeconds"] == 60
    front_door = made["properties"]["frontDoorId"]
    changed = arm.call("PATCH", "fd", {"tags": {"env": "dev"}}, expect=(200,))
    assert changed["tags"] == {"env": "dev"} and changed["properties"]["frontDoorId"] == front_door
    assert arm.names("") == ["fd"]
    assert "fd" in [p["name"] for p in arm.get(f"/subscriptions/{SUB}/providers/Microsoft.Cdn/profiles")["value"]]

    endpoint = arm.put("fd/afdEndpoints/web", location="Global")
    host = endpoint["properties"]["hostName"]
    assert host.startswith("web-") and host.endswith(".azurefd.net")
    again = arm.call("PATCH", "fd/afdEndpoints/web", {"properties": {"enabledState": "Disabled"}}, expect=(200,))
    assert again["properties"]["hostName"] == host and again["properties"]["enabledState"] == "Disabled"
    assert arm.names("fd/afdEndpoints") == ["web"]
    arm.call("POST", "fd/afdEndpoints/web/purge", {"contentPaths": ["/*"]}, expect=(200,))
    arm.refused("POST", "fd/afdEndpoints/web/purge", {"contentPaths": []})

    group = arm.put("fd/originGroups/app")
    lb = group["properties"]["loadBalancingSettings"]
    assert (lb["sampleSize"], lb["successfulSamplesRequired"], lb["additionalLatencyInMilliseconds"]) == (4, 3, 50)
    assert group["properties"]["sessionAffinityState"] == "Disabled"
    route = {"originGroup": ref(group), "patternsToMatch": ["/*"], "linkToDefaultDomain": "Enabled"}
    # A route needs an origin to send to.
    arm.refused("PUT", "fd/afdEndpoints/web/routes/all", {"properties": route})
    origin = arm.put("fd/originGroups/app/origins/one", {"hostName": "one.example.com"})["properties"]
    assert (origin["httpPort"], origin["httpsPort"], origin["priority"], origin["weight"]) == (80, 443, 1, 500)
    arm.call("PATCH", "fd/originGroups/app/origins/one", {"properties": {"weight": 10}}, expect=(200,))
    assert arm.get("fd/originGroups/app/origins/one")["properties"]["weight"] == 10
    assert arm.names("fd/originGroups/app/origins") == ["one"]

    rules = arm.put("fd/ruleSets/headers")
    rule = arm.put("fd/ruleSets/headers/rules/hsts", {"order": 1, "actions": [
        {"name": "ModifyResponseHeader", "parameters": {"headerAction": "Append", "headerName": "x-a", "value": "1"}}]})
    assert rule["properties"]["matchProcessingBehavior"] == "Continue"
    arm.call("PATCH", "fd/ruleSets/headers/rules/hsts", {"properties": {"order": 2}}, expect=(200,))
    assert arm.get("fd/ruleSets/headers/rules/hsts")["properties"]["order"] == 2
    assert arm.names("fd/ruleSets") == ["headers"] and arm.names("fd/ruleSets/headers/rules") == ["hsts"]

    made_route = arm.put("fd/afdEndpoints/web/routes/all", {**route, "ruleSets": [ref(rules)]})["properties"]
    assert made_route["supportedProtocols"] == ["Http", "Https"]
    assert (made_route["forwardingProtocol"], made_route["httpsRedirect"]) == ("MatchRequest", "Disabled")
    arm.refused("PUT", "fd/afdEndpoints/web/routes/other", {"properties": route}, "Conflict", 409)
    arm.call("PATCH", "fd/afdEndpoints/web/routes/all", {"properties": {"forwardingProtocol": "HttpsOnly"}},
             expect=(200,))
    assert arm.get("fd/afdEndpoints/web/routes/all")["properties"]["forwardingProtocol"] == "HttpsOnly"
    assert arm.names("fd/afdEndpoints/web/routes") == ["all"]
    for used in ["fd/originGroups/app", "fd/ruleSets/headers"]:
        arm.refused("DELETE", used)

    arm.call("DELETE", "fd/afdEndpoints/web/routes/all", expect=(200,))
    arm.call("DELETE", "fd/ruleSets/headers/rules/hsts", expect=(200,))
    arm.call("DELETE", "fd/ruleSets/headers", expect=(200,))
    arm.call("DELETE", "fd/originGroups/app/origins/one", expect=(200,))
    arm.call("DELETE", "fd/originGroups/app", expect=(200,))
    arm.call("DELETE", "fd/afdEndpoints/web", expect=(200,))
    arm.put("fd/originGroups/left")
    arm.call("DELETE", "fd", expect=(200,))
    profile(arm)
    assert arm.names("fd/originGroups") == []


def test_custom_domains(arm):
    profile(arm)
    domain = arm.put("fd/customDomains/www", {"hostName": "www.example.com"})["properties"]
    assert domain["domainValidationState"] == "Pending"
    token = domain["validationProperties"]["validationToken"]
    renewed = arm.call("POST", "fd/customDomains/www/refreshValidationToken", expect=(200,))["properties"]
    assert renewed["validationProperties"]["validationToken"] != token
    arm.call("PATCH", "fd/customDomains/www", {"properties": {"tlsSettings": {
        "certificateType": "ManagedCertificate", "minimumTlsVersion": "TLS12"}}}, expect=(200,))
    assert arm.get("fd/customDomains/www")["properties"]["hostName"] == "www.example.com"
    arm.refused("PUT", "fd/customDomains/copy", {"properties": {"hostName": "WWW.example.com"}}, "Conflict", 409)
    assert arm.names("fd/customDomains") == ["www"]

    endpoint = arm.put("fd/afdEndpoints/web", location="Global")
    group = arm.put("fd/originGroups/app")
    arm.put("fd/originGroups/app/origins/one", {"hostName": "one.example.com"})
    arm.put("fd/afdEndpoints/web/routes/r", {
        "originGroup": ref(group), "patternsToMatch": ["/*"],
        "customDomains": [{"id": endpoint["id"].rsplit("/afdEndpoints/", 1)[0] + "/customDomains/www"}]})
    arm.refused("DELETE", "fd/customDomains/www")
    arm.call("DELETE", "fd/afdEndpoints/web/routes/r", expect=(200,))
    arm.call("DELETE", "fd/customDomains/www", expect=(200,))


def test_refusals(arm):
    arm.refused("PUT", "bad", {"location": "Global", "sku": {"name": "Gold"}})
    arm.refused("PUT", "fd/afdEndpoints/web", {"location": "Global"}, "ParentResourceNotFound", 404)
    profile(arm)
    arm.refused("PUT", "fd", {"location": "Global", "sku": {"name": "Premium_AzureFrontDoor"}})
    arm.refused("PUT", "fd/ruleSets/my-rules", {"properties": {}})
    arm.put("fd/originGroups/app")
    for properties in [{}, {"hostName": "a.example.com", "weight": 0}, {"hostName": "a.example.com", "priority": 9}]:
        arm.refused("PUT", "fd/originGroups/app/origins/bad", {"properties": properties})
    arm.refused("PUT", "fd/originGroups/b", {"properties": {"loadBalancingSettings": {
        "sampleSize": 2, "successfulSamplesRequired": 3}}})
    arm.call("GET", "fd/afdEndpoints/nope", expect=(404,))
    arm.call("DELETE", "fd/afdEndpoints/nope", expect=(204,))
