"""Cloud Monitoring dashboards through google-api-python-client."""
import pathlib
import uuid

import httplib2
import pytest
import requests
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from conftest import start

# verifies(L2): gcp/monitoringv1: projects.dashboards.create, projects.dashboards.get, projects.dashboards.list
# verifies(L2): gcp/monitoringv1: projects.dashboards.patch, projects.dashboards.delete

DOC = pathlib.Path(__file__).parents[2] / "specs/gcp/api/monitoring.v1.json"


def dashboards(url):
    api = build_from_document(DOC.read_text(), http=httplib2.Http(),
                              client_options={"api_endpoint": url})
    return api.projects().dashboards()


def refused(call, status, reason=None):
    with pytest.raises(HttpError) as e:
        call.execute()
    assert e.value.resp.status == status, e.value
    if reason:
        assert reason in e.value.content.decode()


def test_lifecycle(mcle):
    api = dashboards(mcle)
    parent = "projects/p" + uuid.uuid4().hex[:8]
    body = {"displayName": "one", "labels": {"a": ""}, "gridLayout": {"widgets": []}}
    refused(api.create(parent=parent, body={"gridLayout": {}}), 400)
    refused(api.create(parent=parent, body={**body, "rowLayout": {}}), 400)
    refused(api.create(parent=parent, body={**body, "name": "projects/other/dashboards/x"}), 400)
    api.create(parent=parent, body=body, validateOnly=True).execute()
    assert api.list(parent=parent).execute()["dashboards"] == []

    made = api.create(parent=parent, body=body).execute()
    api.create(parent=parent, body={**body, "name": f"{parent}/dashboards/two"}).execute()
    refused(api.create(parent=parent, body={**body, "name": f"{parent}/dashboards/two"}), 409)
    first = api.list(parent=parent, pageSize=1).execute()
    rest = api.list(parent=parent, pageSize=1, pageToken=first["nextPageToken"]).execute()
    assert len(first["dashboards"] + rest["dashboards"]) == 2

    name = made["name"]
    # A patch replaces the dashboard, and only if the etag is still current.
    changed = api.patch(name=name, body={"displayName": "new", "etag": made["etag"],
                                         "columnLayout": {}}).execute()
    assert changed["etag"] != made["etag"]
    assert "gridLayout" not in api.get(name=name).execute() and "labels" not in changed
    refused(api.patch(name=name, body={"displayName": "late", "etag": made["etag"]}), 409,
            "ABORTED")
    api.delete(name=name).execute()
    refused(api.get(name=name), 404)
    refused(api.delete(name=name), 404)


@pytest.fixture(scope="module")
def enforced():
    yield from start({"MCLE_IAM": "enforce"})


def test_iam_enforce(enforced):
    project = "p" + uuid.uuid4().hex[:8]
    parent = f"projects/{project}"
    api = dashboards(enforced)
    name = api.create(parent=parent, body={"displayName": "d"}).execute()["name"]

    def grant(*roles):
        roles = ("roles/resourcemanager.projectIamAdmin",) + roles
        requests.post(f"{enforced}/v1/{parent}:setIamPolicy", timeout=10, json={
            "policy": {"bindings": [{"role": r, "members": ["allUsers"]} for r in roles]},
        }).raise_for_status()

    grant()
    calls = [api.get(name=name), api.list(parent=parent), api.delete(name=name),
             api.patch(name=name, body={"displayName": "e"}),
             api.create(parent=parent, body={"displayName": "f"})]
    for call in calls:
        refused(call, 403)
    grant("roles/monitoring.dashboardEditor")
    for call in (calls[0], calls[1], calls[3], calls[4], calls[2]):
        call.execute()
