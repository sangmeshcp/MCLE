# verifies(L2): gcp/monitoring: projects.alertPolicies.create, projects.alertPolicies.get, projects.alertPolicies.list, projects.alertPolicies.patch, projects.alertPolicies.delete
# verifies(L2): gcp/monitoring: projects.metricDescriptors.delete, projects.monitoredResourceDescriptors.get
"""Alert policies and descriptor reads through the discovery client built from the vendored spec.

The Monitoring GAPIC clients have no REST transport, so the discovery client is the unchanged
official client that can reach the emulator.
"""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def api(mcle):
    doc = (SPECS / "monitoring.v3.json").read_text()
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"}).projects()


@pytest.fixture
def parent():
    return "projects/p" + uuid.uuid4().hex[:8]


def policy(name, **extra):
    return {"displayName": name, "combiner": "OR", "conditions": [{
        "displayName": "high", "conditionThreshold": {"filter": 'metric.type="x"', "comparison": "COMPARISON_GT",
                                                      "thresholdValue": 1, "duration": "60s"}}], **extra}


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_alert_policy_lifecycle(api, parent):
    created = api.alertPolicies().create(name=parent, body=policy("cpu")).execute()
    name = created["name"]
    assert name.startswith(f"{parent}/alertPolicies/") and created["enabled"] is True
    assert created["conditions"][0]["conditionThreshold"]["comparison"] == "COMPARISON_GT"

    assert api.alertPolicies().get(name=name).execute() == created

    patched = api.alertPolicies().patch(name=name, updateMask="displayName", body={"displayName": "cpu2"}).execute()
    assert patched["displayName"] == "cpu2" and patched["combiner"] == "OR" and patched["enabled"] is True
    off = api.alertPolicies().patch(name=name, updateMask="enabled", body={"enabled": False}).execute()
    assert off["enabled"] is False and off["displayName"] == "cpu2"

    second = api.alertPolicies().create(name=parent, body=policy("mem")).execute()
    listed = api.alertPolicies().list(name=parent).execute()
    assert sorted(p["displayName"] for p in listed["alertPolicies"]) == ["cpu2", "mem"]
    assert listed["totalSize"] == 2

    api.alertPolicies().delete(name=name).execute()
    assert [p["name"] for p in api.alertPolicies().list(name=parent).execute()["alertPolicies"]] == [second["name"]]
    assert status(api.alertPolicies().get(name=name)) == 404
    assert status(api.alertPolicies().delete(name=name)) == 404
    assert status(api.alertPolicies().patch(name=name, body={"displayName": "x"})) == 404


def test_alert_policy_validation_and_paging(api, parent):
    assert status(api.alertPolicies().create(name=parent, body={"combiner": "OR"})) == 400
    for n in ("a", "b", "c"):
        api.alertPolicies().create(name=parent, body=policy(n)).execute()
    page = api.alertPolicies().list(name=parent, pageSize=2).execute()
    assert len(page["alertPolicies"]) == 2 and page["nextPageToken"]
    rest = api.alertPolicies().list(name=parent, pageSize=2, pageToken=page["nextPageToken"]).execute()
    assert len(rest["alertPolicies"]) == 1 and "nextPageToken" not in rest
    assert api.alertPolicies().list(name="projects/empty-" + parent[-8:]).execute().get("alertPolicies", []) == []


def test_descriptors(api, parent):
    got = api.monitoredResourceDescriptors().get(name=f"{parent}/monitoredResourceDescriptors/gce_instance").execute()
    assert got["type"] == "gce_instance" and {l["key"] for l in got["labels"]} >= {"project_id", "zone"}
    assert status(api.monitoredResourceDescriptors().get(name=f"{parent}/monitoredResourceDescriptors/nope")) == 404

    metric = f"{parent}/metricDescriptors/custom.googleapis.com/{uuid.uuid4().hex[:6]}"
    api.metricDescriptors().create(name=parent, body={
        "type": metric.split("/metricDescriptors/")[1], "metricKind": "GAUGE", "valueType": "INT64"}).execute()
    api.metricDescriptors().delete(name=metric).execute()
    assert status(api.metricDescriptors().get(name=metric)) == 404
    assert status(api.metricDescriptors().delete(name=metric)) == 404
