# verifies(L2): gcp/cloudscheduler: projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.patch, projects.locations.jobs.delete
# verifies(L2): gcp/cloudscheduler: projects.locations.jobs.pause, projects.locations.jobs.resume
"""Cloud Scheduler through the discovery client built from the vendored cloudscheduler/v1 document."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def jobs(mcle):
    doc = (SPECS / "cloudscheduler.v1.json").read_text()
    svc = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    return svc.projects().locations().jobs()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_job_lifecycle(jobs):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    name = f"{parent}/jobs/nightly"
    body = {"name": name, "schedule": "0 3 * * *", "httpTarget": {"uri": "https://example.test/hook", "httpMethod": "POST"}}
    created = jobs.create(parent=parent, body=body).execute()
    assert created["name"] == name and created["state"] == "ENABLED" and created["timeZone"] == "Etc/UTC"
    assert jobs.get(name=name).execute()["schedule"] == "0 3 * * *"
    assert status(jobs.create(parent=parent, body=body)) == 409
    assert status(jobs.get(name=f"{parent}/jobs/missing")) == 404

    jobs.create(parent=parent, body={"name": f"{parent}/jobs/other", "schedule": "* * * * *", "httpTarget": {"uri": "https://example.test/o"}}).execute()
    listed = jobs.list(parent=parent).execute()["jobs"]
    assert sorted(j["name"].rsplit("/", 1)[1] for j in listed) == ["nightly", "other"]

    patched = jobs.patch(name=name, updateMask="schedule,description", body={"schedule": "0 4 * * *", "description": "later"}).execute()
    assert patched["schedule"] == "0 4 * * *" and patched["description"] == "later"
    assert jobs.get(name=name).execute()["httpTarget"]["uri"] == "https://example.test/hook"

    nested = jobs.patch(name=name, updateMask="httpTarget.uri", body={"httpTarget": {"uri": "https://example.test/new"}}).execute()
    assert nested["httpTarget"]["uri"] == "https://example.test/new" and nested["httpTarget"]["httpMethod"] == "POST"

    jobs.delete(name=f"{parent}/jobs/other").execute()
    assert status(jobs.get(name=f"{parent}/jobs/other")) == 404


def test_pause_resume_run(jobs):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/europe-west1"
    name = f"{parent}/jobs/j"
    jobs.create(parent=parent, body={"name": name, "schedule": "*/5 * * * *", "httpTarget": {"uri": "https://example.test/x"}}).execute()
    assert jobs.pause(name=name, body={}).execute()["state"] == "PAUSED"
    assert jobs.get(name=name).execute()["state"] == "PAUSED"
    assert jobs.resume(name=name, body={}).execute()["state"] == "ENABLED"
