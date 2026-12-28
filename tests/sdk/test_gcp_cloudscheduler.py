# verifies(L2): gcp/cloudscheduler: projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.patch, projects.locations.jobs.delete
# verifies(L2): gcp/cloudscheduler: projects.locations.jobs.pause, projects.locations.jobs.resume, projects.locations.jobs.run
"""Cloud Scheduler through the discovery client built from the vendored cloudscheduler/v1 document."""
import base64
import pathlib
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import httplib2
import pytest
import requests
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


def test_run_delivers_to_the_target(mcle, jobs):
    project = "p" + uuid.uuid4().hex[:8]
    parent = f"projects/{project}/locations/us-central1"
    topic = f"projects/{project}/topics/ticks"
    requests.put(f"{mcle}/v1/{topic}", json={}, timeout=10).raise_for_status()
    sub = f"projects/{project}/subscriptions/ticks"
    requests.put(f"{mcle}/v1/{sub}", json={"topic": topic}, timeout=10).raise_for_status()

    seen = []

    class Target(BaseHTTPRequestHandler):
        def do_POST(self):
            seen.append((self.path, dict(self.headers), self.rfile.read(int(self.headers["content-length"]))))
            self.send_response(204)
            self.end_headers()

        def log_message(self, *args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Target)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_address[1]}/hook"
    email = f"cron@{project}.iam.gserviceaccount.com"
    jobs.create(parent=parent, body={"name": f"{parent}/jobs/web", "schedule": "* * * * *", "httpTarget": {
        "uri": url, "body": base64.b64encode(b"tick").decode(), "oidcToken": {"serviceAccountEmail": email}}}).execute()
    ran = jobs.run(name=f"{parent}/jobs/web", body={}).execute()
    server.shutdown()
    assert ran["status"] == {} and ran["lastAttemptTime"]
    path, headers, body = seen[0]
    assert path == "/hook" and body == b"tick" and headers["authorization"].startswith("Bearer ")
    assert headers["x-cloudscheduler-jobname"] == "web"

    failed = jobs.run(name=f"{parent}/jobs/web", body={}).execute()
    assert failed["status"]["code"] == 14

    jobs.create(parent=parent, body={"name": f"{parent}/jobs/bus", "schedule": "* * * * *", "pubsubTarget": {
        "topicName": topic, "data": base64.b64encode(b"hello").decode()}}).execute()
    assert jobs.run(name=f"{parent}/jobs/bus", body={}).execute()["status"] == {}
    deadline = time.time() + 10
    while True:
        got = requests.post(f"{mcle}/v1/{sub}:pull", json={"maxMessages": 1}, timeout=10).json()
        if got.get("receivedMessages") or time.time() > deadline:
            break
        time.sleep(0.05)
    assert base64.b64decode(got["receivedMessages"][0]["message"]["data"]) == b"hello"


def test_a_job_that_runs_itself_is_stopped(jobs):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    name = f"{parent}/jobs/loop"
    jobs.create(parent=parent, body={"name": name, "schedule": "* * * * *", "httpTarget": {
        "uri": f"https://cloudscheduler.googleapis.com/v1/{name}:run",
        "headers": {"x-mcle-depth": "0"}, "body": base64.b64encode(b"{}").decode()}}).execute()
    began = time.time()
    assert jobs.run(name=name, body={}).execute()["lastAttemptTime"]
    assert time.time() - began < 10
