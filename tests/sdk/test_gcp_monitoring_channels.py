# verifies(L2): gcp/monitoring: projects.notificationChannels.create, projects.notificationChannels.get, projects.notificationChannels.list, projects.notificationChannels.patch, projects.notificationChannels.delete
"""Notification channels through the discovery client; the GAPIC client has no REST transport."""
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


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def email(name, address="ops@example.com"):
    return {"type": "email", "displayName": name, "labels": {"email_address": address}}


def test_channel_lifecycle(api, parent):
    ch = api.notificationChannels().create(name=parent, body=email("ops")).execute()
    name = ch["name"]
    assert name.startswith(f"{parent}/notificationChannels/")
    assert ch["enabled"] is True and ch["verificationStatus"] == "VERIFICATION_STATUS_UNSPECIFIED"
    assert api.notificationChannels().get(name=name).execute() == ch

    patched = api.notificationChannels().patch(name=name, updateMask="displayName", body={"displayName": "oncall"}).execute()
    assert patched["displayName"] == "oncall" and patched["labels"] == {"email_address": "ops@example.com"}
    off = api.notificationChannels().patch(name=name, updateMask="enabled", body={"enabled": False}).execute()
    assert off["enabled"] is False and off["displayName"] == "oncall"

    other = api.notificationChannels().create(name=parent, body=email("second", "b@example.com")).execute()
    listed = api.notificationChannels().list(name=parent).execute()
    assert sorted(c["displayName"] for c in listed["notificationChannels"]) == ["oncall", "second"]

    api.notificationChannels().delete(name=name).execute()
    assert [c["name"] for c in api.notificationChannels().list(name=parent).execute()["notificationChannels"]] == [other["name"]]
    assert status(api.notificationChannels().get(name=name)) == 404
    assert status(api.notificationChannels().delete(name=name)) == 404
    assert status(api.notificationChannels().patch(name=name, body={"displayName": "x"})) == 404


def test_channel_validation_and_paging(api, parent):
    assert status(api.notificationChannels().create(name=parent, body={"displayName": "no-type"})) == 400
    for n in ("a", "b", "c"):
        api.notificationChannels().create(name=parent, body=email(n)).execute()
    page = api.notificationChannels().list(name=parent, pageSize=2).execute()
    assert len(page["notificationChannels"]) == 2 and page["nextPageToken"]
    rest = api.notificationChannels().list(name=parent, pageSize=2, pageToken=page["nextPageToken"]).execute()
    assert len(rest["notificationChannels"]) == 1 and "nextPageToken" not in rest
