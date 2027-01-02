# verifies(L2): azure/monitor: MetricAlerts_CreateOrUpdate, MetricAlerts_Get, MetricAlerts_Update, MetricAlerts_Delete, MetricAlerts_ListByResourceGroup, MetricAlerts_ListBySubscription
# verifies(L2): azure/monitor: MetricAlertsStatus_List, MetricAlertsStatus_ListByName
# verifies(L2): azure/monitor: ActionGroups_CreateOrUpdate, ActionGroups_Get, ActionGroups_Update, ActionGroups_Delete, ActionGroups_ListByResourceGroup, ActionGroups_ListBySubscriptionId
# verifies(L2): azure/monitor: ActionGroups_CreateNotificationsAtActionGroupResourceLevel, ActionGroups_GetTestNotificationsAtActionGroupResourceLevel
# verifies(L2): azure/monitor: ActivityLogAlerts_CreateOrUpdate, ActivityLogAlerts_Get, ActivityLogAlerts_Update, ActivityLogAlerts_Delete, ActivityLogAlerts_ListByResourceGroup, ActivityLogAlerts_ListBySubscriptionId
# verifies(L2): azure/monitor: AutoscaleSettings_CreateOrUpdate, AutoscaleSettings_Get, AutoscaleSettings_Update, AutoscaleSettings_Delete, AutoscaleSettings_ListByResourceGroup, AutoscaleSettings_ListBySubscription
"""Alerts, action groups and autoscale settings. The SDK package azure-mgmt-monitor is not among
the test requirements, so this speaks REST."""
import json
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest
import requests

from conftest import start
from test_azure_arm_resources import SUB

AUTH = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}
NOW = "2026-03-01T12:00:00Z"
VERSIONS = {"metricAlerts": "2018-03-01", "actionGroups": "2023-01-01",
            "activityLogAlerts": "2020-10-01", "autoscalesettings": "2022-10-01",
            "components": "2020-02-02"}


@pytest.fixture(scope="module")
def emulator():
    yield from start({"MCLE_CLOCK": f"fixed:{NOW}"})


@pytest.fixture
def hook():
    seen = []

    class Hook(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.end_headers()

        def log_message(self, *a):
            pass

    server = HTTPServer(("127.0.0.1", 0), Hook)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    yield f"http://127.0.0.1:{server.server_port}/hook", seen
    server.shutdown()


class Group:
    def __init__(self, url):
        self.url = url
        self.name = f"rg-mon-{uuid.uuid4().hex[:8]}"
        self.id = f"/subscriptions/{SUB}/resourceGroups/{self.name}"
        r = requests.put(f"{url}{self.id}?api-version=2021-04-01", json={"location": "eastus"}, headers=AUTH)
        r.raise_for_status()

    def rid(self, kind, name):
        return f"{self.id}/providers/Microsoft.Insights/{kind}/{name}"

    def call(self, method, kind, path="", status=(200,), body=None):
        base = f"{self.url}{self.id}/providers/Microsoft.Insights/{kind}"
        r = requests.request(method, f"{base}{path}?api-version={VERSIONS[kind]}", json=body, headers=AUTH)
        assert r.status_code in status, f"{r.status_code} {r.text}"
        return r.json() if r.content else None


def action_group(group, name="ag", **receivers):
    return group.call("PUT", "actionGroups", f"/{name}", (200, 201), {
        "location": "Global", "properties": {"groupShortName": "ops", **receivers}})


def component(group):
    return group.call("PUT", "components", "/app", (200, 201), {
        "location": "eastus", "kind": "web", "properties": {"Application_Type": "web"}})


def alert(group, criteria, **props):
    return {"location": "global", "properties": {
        "severity": 2, "scopes": [group.rid("components", "app")], "evaluationFrequency": "PT1M",
        "windowSize": "PT5M", "criteria": {
            "odata.type": "Microsoft.Azure.Monitor.SingleResourceMultipleMetricCriteria", "allOf": criteria},
        "actions": [{"actionGroupId": group.rid("actionGroups", "ag")}], **props}}


def failed_requests(threshold=1):
    return {"criterionType": "StaticThresholdCriterion", "name": "failed", "metricName": "requests/failed",
            "metricNamespace": "microsoft.insights/components", "operator": "GreaterThan",
            "threshold": threshold, "timeAggregation": "Count"}


def advance(url, seconds):
    r = requests.post(f"{url}/_mcle/clock/advance", json={"ms": seconds * 1000})
    r.raise_for_status()
    return r.json()["now"]


def track(url, ikey, base_type, data, at):
    stamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(at))
    r = requests.post(f"{url}/v2/track", json=[{
        "name": "x", "time": stamp, "iKey": ikey, "data": {"baseType": base_type, "baseData": data}}])
    assert r.status_code == 200, r.text


def wait_for(check):
    end = time.time() + 5
    while not check() and time.time() < end:
        time.sleep(0.05)
    assert check()


def mailbox(url):
    return requests.get(f"{url}/_mcle/mailbox?cloud=azure").json()


def test_action_groups(emulator, hook):
    url, seen = hook
    group = Group(emulator)
    made = action_group(group, emailReceivers=[{"name": "mail", "emailAddress": "ops@example.com"}],
                        webhookReceivers=[{"name": "hook", "serviceUri": url, "useCommonAlertSchema": True}],
                        smsReceivers=[{"name": "sms", "countryCode": "44", "phoneNumber": "7700900123"}],
                        voiceReceivers=[{"name": "voice", "countryCode": "44", "phoneNumber": "7700900123"}])
    assert made["type"] == "Microsoft.Insights/actionGroups" and made["location"] == "global"
    assert made["properties"]["enabled"] is True and made["properties"]["armRoleReceivers"] == []
    assert group.call("GET", "actionGroups", "/ag")["properties"]["groupShortName"] == "ops"
    assert group.call("PATCH", "actionGroups", "/ag", body={"tags": {"t": "1"}})["tags"] == {"t": "1"}
    assert [g["name"] for g in group.call("GET", "actionGroups")["value"]] == ["ag"]
    listed = requests.get(f"{emulator}/subscriptions/{SUB}/providers/Microsoft.Insights/actionGroups"
                          "?api-version=2023-01-01", headers=AUTH).json()
    assert made["id"] in [g["id"] for g in listed["value"]]

    for bad in [{"groupShortName": "much-too-long-a-name"}, {"groupShortName": "a", "emailReceivers": [
            {"name": "x", "emailAddress": "nobody"}]},
            {"groupShortName": "a", "webhookReceivers": [{"name": "x", "serviceUri": "ftp://x"}]}]:
        group.call("PUT", "actionGroups", "/bad", (400,), {"location": "global", "properties": bad})

    before = len(mailbox(emulator))
    base = f"{emulator}{made['id']}"
    r = requests.post(f"{base}/createNotifications?api-version=2023-01-01", headers=AUTH, json={
        "alertType": "metricstaticthreshold",
        "webhookReceivers": [{"name": "hook", "serviceUri": url}],
        "emailReceivers": [{"name": "mail", "emailAddress": "ops@example.com"}],
        "voiceReceivers": [{"name": "voice", "countryCode": "44", "phoneNumber": "7700900123"}]})
    assert r.status_code == 202, r.text
    status = requests.get(r.headers["location"], headers=AUTH).json()
    assert status["state"] == "Complete"
    assert {(d["Name"], d["Status"]) for d in status["actionDetails"]} == {
        ("hook", "Succeeded"), ("mail", "Succeeded"), ("voice", "Failed")}
    assert seen[-1]["schemaId"] == "AzureMonitorMetricAlert" and len(mailbox(emulator)) == before + 1

    group.call("DELETE", "actionGroups", "/ag")
    group.call("GET", "actionGroups", "/ag", (404,))


def test_metric_alert_fires_and_resolves(emulator, hook):
    url, seen = hook
    group = Group(emulator)
    action_group(group, emailReceivers=[{"name": "mail", "emailAddress": "oncall@example.com"}],
                 webhookReceivers=[{"name": "hook", "serviceUri": url, "useCommonAlertSchema": True}],
                 smsReceivers=[{"name": "sms", "countryCode": "44", "phoneNumber": "7700900999"}])
    ikey = component(group)["properties"]["InstrumentationKey"]
    made = group.call("PUT", "metricAlerts", "/failures", (200,), alert(group, [failed_requests()]))
    assert made["properties"]["autoMitigate"] is True
    assert group.call("GET", "metricAlerts", "/failures")["properties"]["severity"] == 2
    assert [a["name"] for a in group.call("GET", "metricAlerts")["value"]] == ["failures"]
    assert group.call("GET", "metricAlerts", "/failures/status")["value"] == []

    now = advance(emulator, 0)
    for i in range(3):
        track(emulator, ikey, "RequestData", {"id": f"r{i}", "name": "GET /", "duration": "00:00:00.1",
                                              "responseCode": "500", "success": False}, now)
    sent = len(mailbox(emulator))
    advance(emulator, 61)
    wait_for(lambda: len(seen) == 1 and len(mailbox(emulator)) == sent + 2)
    essentials = seen[0]["data"]["essentials"]
    assert essentials["monitorCondition"] == "Fired" and essentials["severity"] == "Sev2"
    assert seen[0]["data"]["alertContext"]["condition"]["allOf"][0]["metricValue"] == 3
    status = group.call("GET", "metricAlerts", "/failures/status")["value"]
    assert [s["properties"]["status"] for s in status] == ["Unhealthy"]
    assert group.call("GET", "metricAlerts", "/failures/status/default")["value"] == status

    # Still firing: no second notice. Out of the window: resolved.
    advance(emulator, 61)
    time.sleep(0.5)
    assert len(seen) == 1
    advance(emulator, 600)
    wait_for(lambda: len(seen) == 2)
    assert seen[1]["data"]["essentials"]["monitorCondition"] == "Resolved"

    assert group.call("PATCH", "metricAlerts", "/failures",
                      body={"properties": {"enabled": False}})["properties"]["enabled"] is False
    group.call("DELETE", "metricAlerts", "/failures")
    group.call("GET", "metricAlerts", "/failures", (404,))


def test_custom_metric_by_dimension(emulator, hook):
    url, seen = hook
    group = Group(emulator)
    action_group(group, webhookReceivers=[{"name": "hook", "serviceUri": url}])
    ikey = component(group)["properties"]["InstrumentationKey"]
    group.call("PUT", "metricAlerts", "/queue", (200,), alert(group, [{
        "name": "depth", "metricName": "queueDepth", "metricNamespace": "Azure.ApplicationInsights",
        "operator": "GreaterThan", "threshold": 10, "timeAggregation": "Average",
        "dimensions": [{"name": "queue", "operator": "Include", "values": ["*"]}]}]))
    now = advance(emulator, 0)
    for queue, value in [("a", 50), ("b", 1)]:
        track(emulator, ikey, "MetricData", {"metrics": [{"name": "queueDepth", "value": value}],
                                             "properties": {"queue": queue}}, now)
    advance(emulator, 61)
    wait_for(lambda: len(seen) == 1)
    status = group.call("GET", "metricAlerts", "/queue/status")["value"]
    assert {s["name"]: s["properties"]["status"] for s in status} == {"a": "Unhealthy", "b": "Healthy"}


def test_metric_alert_rules(emulator):
    group = Group(emulator)
    action_group(group)
    component(group)
    good = alert(group, [failed_requests()])
    for change in [{"severity": 9}, {"windowSize": "PT2M"}, {"scopes": [group.rid("components", "none")]},
                   {"actions": [{"actionGroupId": group.rid("actionGroups", "none")}]}]:
        body = json.loads(json.dumps(good))
        body["properties"].update(change)
        group.call("PUT", "metricAlerts", "/x", (400,), body)
    dynamic = alert(group, [{**failed_requests(), "criterionType": "DynamicThresholdCriterion"}])
    error = group.call("PUT", "metricAlerts", "/x", (400,), dynamic)["error"]
    assert "dynamic" in error["message"]
    # A resource MCLE has no metrics for can be watched; its alert reports no status.
    web = alert(group, [failed_requests()], scopes=[group.id])
    group.call("PUT", "metricAlerts", "/elsewhere", (200,), web)
    advance(emulator, 61)
    time.sleep(0.3)
    assert group.call("GET", "metricAlerts", "/elsewhere/status")["value"] == []


def test_activity_log_alerts(emulator):
    group = Group(emulator)
    action_group(group)
    body = {"location": "Global", "properties": {
        "scopes": [group.id], "condition": {"allOf": [{"field": "category", "equals": "Administrative"}]},
        "actions": {"actionGroups": [{"actionGroupId": group.rid("actionGroups", "ag")}]}}}
    made = group.call("PUT", "activityLogAlerts", "/writes", (200, 201), body)
    assert made["properties"]["enabled"] is True and made["location"] == "global"
    assert group.call("GET", "activityLogAlerts", "/writes")["name"] == "writes"
    off = group.call("PATCH", "activityLogAlerts", "/writes", body={"properties": {"enabled": False}})
    assert off["properties"]["enabled"] is False and off["properties"]["scopes"] == [group.id]
    assert len(group.call("GET", "activityLogAlerts")["value"]) == 1
    assert requests.get(f"{emulator}/subscriptions/{SUB}/providers/Microsoft.Insights/activityLogAlerts"
                        "?api-version=2020-10-01", headers=AUTH).json()["value"]
    body["properties"]["condition"] = {"allOf": [{"field": "level", "equals": "Error"}]}
    group.call("PUT", "activityLogAlerts", "/bad", (400,), body)
    group.call("DELETE", "activityLogAlerts", "/writes")


def test_autoscale_settings(emulator):
    group = Group(emulator)
    target = component(group)["id"]
    rule = {"metricTrigger": {"metricName": "CpuPercentage", "metricResourceUri": target, "timeGrain": "PT1M",
                              "statistic": "Average", "timeWindow": "PT5M", "timeAggregation": "Average",
                              "operator": "GreaterThan", "threshold": 75},
            "scaleAction": {"direction": "Increase", "type": "ChangeCount", "value": "1", "cooldown": "PT5M"}}
    body = {"location": "eastus", "properties": {"enabled": True, "targetResourceUri": target, "profiles": [
        {"name": "default", "capacity": {"minimum": "1", "maximum": "3", "default": "1"}, "rules": [rule]}]}}
    made = group.call("PUT", "autoscalesettings", "/scale", (200, 201), body)
    assert made["properties"]["profiles"][0]["capacity"]["maximum"] == "3"
    assert group.call("GET", "autoscalesettings", "/scale")["name"] == "scale"
    tagged = group.call("PATCH", "autoscalesettings", "/scale", body={"tags": {"a": "b"}})
    assert tagged["tags"] == {"a": "b"}
    assert len(group.call("GET", "autoscalesettings")["value"]) == 1
    assert requests.get(f"{emulator}/subscriptions/{SUB}/providers/Microsoft.Insights/autoscalesettings"
                        "?api-version=2022-10-01", headers=AUTH).json()["value"]
    # One enabled setting per target, and sensible capacity.
    group.call("PUT", "autoscalesettings", "/second", (409,), body)
    body["properties"]["profiles"][0]["capacity"]["default"] = "9"
    group.call("PUT", "autoscalesettings", "/scale", (400,), body)
    group.call("DELETE", "autoscalesettings", "/scale", (200, 204))
