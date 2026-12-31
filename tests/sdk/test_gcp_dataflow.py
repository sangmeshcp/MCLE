# verifies(L1): gcp/dataflow: projects.jobs.create, projects.jobs.get, projects.jobs.list, projects.jobs.update, projects.jobs.getMetrics, projects.jobs.messages.list, projects.jobs.aggregated
# verifies(L1): gcp/dataflow: projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.update, projects.locations.jobs.getMetrics, projects.locations.jobs.messages.list
# verifies(L1): gcp/dataflow: projects.templates.create, projects.templates.launch, projects.locations.templates.create, projects.locations.templates.launch, projects.locations.flexTemplates.launch
"""Dataflow jobs as records, through Google's discovery client. Nothing runs."""
import base64
import contextlib
import json
import uuid

import httplib2
import pytest
import requests
from googleapiclient.discovery import build
from googleapiclient.errors import HttpError

from conftest import start

started = contextlib.contextmanager(start)


def api(base):
    return build("dataflow", "v1b3", http=httplib2.Http(), static_discovery=True, cache_discovery=False,
                 client_options={"api_endpoint": f"{base}/_gcp/dataflow/"}).projects()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_jobs_and_templates():
    project = "df" + uuid.uuid4().hex[:8]
    with started() as url:
        projects = api(url)
        regional = projects.locations().jobs()
        scope = {"projectId": project, "location": "europe-west1"}
        job = regional.create(**scope, body={"name": "words"}).execute()
        assert job["currentState"] == "JOB_STATE_RUNNING" and job["location"] == "europe-west1"
        assert status(regional.create(**scope, body={"name": "words"})) == 409
        assert regional.get(**scope, jobId=job["id"]).execute()["name"] == "words"
        assert regional.getMetrics(**scope, jobId=job["id"]).execute()["metrics"] == []
        assert regional.messages().list(**scope, jobId=job["id"]).execute() == {}

        launched = projects.locations().templates().launch(
            **scope, gcsPath="gs://dataflow-templates/latest/Word_Count",
            body={"jobName": "launched", "parameters": {"output": "gs://b/o"}}).execute()["job"]
        created = projects.locations().templates().create(
            **scope, body={"jobName": "created", "gcsPath": "gs://t/x"}).execute()
        flex = projects.locations().flexTemplates().launch(**scope, body={"launchParameter": {
            "jobName": "flex", "containerSpecGcsPath": "gs://t/spec.json"}}).execute()["job"]
        assert status(projects.locations().templates().launch(**scope, gcsPath="", body={"jobName": "n"})) == 400
        projects.templates().launch(projectId=project, gcsPath="gs://t/x", body={"jobName": "global"}).execute()
        projects.templates().create(projectId=project,
                                    body={"jobName": "global2", "gcsPath": "gs://t/x"}).execute()

        names = lambda reply: sorted(j["name"] for j in reply.get("jobs", []))
        assert names(regional.list(**scope).execute()) == ["created", "flex", "launched", "words"]
        everything = ["created", "flex", "global", "global2", "launched", "words"]
        assert names(projects.jobs().list(projectId=project).execute()) == everything
        assert names(projects.jobs().aggregated(projectId=project).execute()) == everything

        cancel = {"requestedState": "JOB_STATE_CANCELLED"}
        regional.update(**scope, jobId=job["id"], body=cancel).execute()
        assert regional.get(**scope, jobId=job["id"]).execute()["currentState"] == "JOB_STATE_CANCELLED"
        assert status(regional.update(**scope, jobId=job["id"], body=cancel)) == 400
        for other in (launched, created, flex):
            projects.jobs().update(projectId=project, jobId=other["id"],
                                   body={"requestedState": "JOB_STATE_DRAINED"}).execute()
        assert names(regional.list(**scope, filter="TERMINATED").execute()) == ["created", "flex", "launched", "words"]
        assert regional.create(**scope, body={"name": "words"}).execute()["id"] != job["id"]

        legacy = projects.jobs()
        made = legacy.create(projectId=project, body={"name": "old"}).execute()
        assert legacy.get(projectId=project, jobId=made["id"]).execute()["location"] == "us-central1"
        legacy.getMetrics(projectId=project, jobId=made["id"]).execute()
        legacy.messages().list(projectId=project, jobId=made["id"]).execute()


def test_allow_and_deny():
    project = "df" + uuid.uuid4().hex[:8]
    part = lambda v: base64.urlsafe_b64encode(json.dumps(v).encode()).decode().rstrip("=")

    def call(who, request):
        email = f"{who}@{project}.iam.gserviceaccount.com"
        request.headers["authorization"] = f"Bearer {part({'alg': 'RS256'})}.{part({'email': email})}.c2ln"
        return request

    with started({"MCLE_IAM": "enforce"}) as url:
        requests.post(f"{url}/v1/projects/{project}:setIamPolicy", timeout=30, json={"policy": {"bindings": [
            {"role": "roles/dataflow.viewer",
             "members": [f"serviceAccount:viewer@{project}.iam.gserviceaccount.com"]}]}}).raise_for_status()
        jobs = api(url).locations().jobs()
        scope = {"projectId": project, "location": "us-central1"}
        call("viewer", jobs.list(**scope)).execute()
        assert status(call("viewer", jobs.create(**scope, body={"name": "n"}))) == 403
        assert status(call("stranger", jobs.list(**scope))) == 403
