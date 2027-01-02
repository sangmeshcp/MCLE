# verifies(L2): gcp/batch: projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.delete, projects.locations.jobs.cancel
# verifies(L2): gcp/batch: projects.locations.jobs.taskGroups.tasks.get, projects.locations.jobs.taskGroups.tasks.list
# verifies(L2): gcp/batch: projects.locations.operations.get, projects.locations.operations.list, projects.locations.operations.cancel, projects.locations.operations.delete
"""Google Batch through Google's discovery client, with the stand-in container CLI."""
import json
import pathlib
import urllib.request
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

from compute_fake import emulator, linux, until

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "batch.v1.json"


def api(url):
    options = {"api_endpoint": f"{url}/_gcp/batch/"}
    return build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options).projects().locations()


@pytest.fixture
def parent():
    return f"projects/b{uuid.uuid4().hex[:8]}/locations/us-central1"


def refused(call, status, text=""):
    with pytest.raises(HttpError) as e:
        call.execute()
    body = json.loads(e.value.content)["error"]
    assert (e.value.resp.status, text in body["message"]) == (status, True), body


def job(image="exit-0", count=1, task=None, **more):
    spec = {"runnables": [{"container": {"imageUri": image}}], **(task or {})}
    return {"taskGroups": [{"taskCount": str(count), "parallelism": "2", "taskSpec": spec}], **more}


def test_needs_sidecars_and_refuses_what_it_cannot_run(mcle, parent):
    jobs = api(mcle).jobs()
    refused(jobs.create(parent=parent, jobId="a", body=job()), 501, "sidecars")
    refused(jobs.create(parent=parent, jobId="a", body={"taskGroups": []}), 400, "task group")
    script = {"taskGroups": [{"taskSpec": {"runnables": [{"script": {"text": "true"}}]}}]}
    refused(jobs.create(parent=parent, jobId="a", body=script), 400, "script")
    refused(jobs.create(parent=parent, jobId="a", body=job(task={"volumes": [{"mountPath": "/m"}]})), 400, "volumes")
    refused(jobs.get(name=f"{parent}/jobs/a"), 404)


@linux
def test_tasks_run_retry_and_log(tmp_path, parent):
    for mcle in emulator(tmp_path):
        locations = api(mcle.url)
        jobs = locations.jobs()
        project = parent.split("/")[1]
        body = job("exit-0", 3, logsPolicy={"destination": "CLOUD_LOGGING"}, labels={"team": "a"})
        body["taskGroups"][0]["taskSpec"]["environment"] = {"variables": {"MODE": "x"}}
        made = jobs.create(parent=parent, jobId="ok", requestId="r1", body=body).execute()
        name = f"{parent}/jobs/ok"
        assert made["name"] == name and made["status"]["state"] == "QUEUED"
        assert jobs.create(parent=parent, jobId="ok", requestId="r1", body=body).execute()["uid"] == made["uid"]
        refused(jobs.create(parent=parent, jobId="ok", body=body), 409)

        def state(of):
            return jobs.get(name=of).execute()["status"]["state"]

        until(lambda: state(name) in ("SUCCEEDED", "FAILED"), "the job")
        done = jobs.get(name=name).execute()
        assert done["status"]["state"] == "SUCCEEDED", done
        assert done["status"]["taskGroups"]["group0"]["counts"] == {"SUCCEEDED": "3"}
        runs = [c["env"] for c in mcle.calls() if "env" in c]
        assert sorted(e["BATCH_TASK_INDEX"] for e in runs) == ["0", "1", "2"]
        assert all(e["MODE"] == "x" and e["BATCH_TASK_COUNT"] == "3" for e in runs)

        def logged():
            asked = {"resourceNames": [f"projects/{project}"],
                     "filter": f'logName="projects/{project}/logs/batch_task_logs"'}
            ask = urllib.request.Request(f"{mcle.url}/_gcp/logging/v2/entries:list", json.dumps(asked).encode(),
                                         {"Content-Type": "application/json"})
            with urllib.request.urlopen(ask) as r:
                return [e for e in json.load(r).get("entries", []) if e["textPayload"] == "started exit-0"]

        assert len({e["labels"]["task_id"] for e in until(lambda: len(logged()) == 3 and logged(), "logs")}) == 3

        tasks = jobs.taskGroups().tasks()
        listed = tasks.list(parent=f"{name}/taskGroups/group0").execute()["tasks"]
        assert [t["status"]["state"] for t in listed] == ["SUCCEEDED"] * 3
        one = tasks.get(name=f"{name}/taskGroups/group0/tasks/1").execute()
        assert one["status"]["statusEvents"][-1]["taskExecution"] == {"exitCode": 0}
        assert [j["name"] for j in jobs.list(parent=parent, filter="labels.team=a").execute()["jobs"]] == [name]

        failing = job("exit-3", task={"maxRetryCount": 1})
        jobs.create(parent=parent, jobId="bad", body=failing).execute()
        bad = f"{parent}/jobs/bad"
        until(lambda: state(bad) == "FAILED", "the failure")
        events = tasks.get(name=f"{bad}/taskGroups/group0/tasks/0").execute()["status"]["statusEvents"]
        assert [e["taskExecution"]["exitCode"] for e in events if "taskExecution" in e] == [3, 3]

        policy = {"action": "FAIL_TASK", "actionCondition": {"exitCodes": [3]}}
        jobs.create(parent=parent, jobId="once",
                    body=job("exit-3", task={"maxRetryCount": 2, "lifecyclePolicies": [policy]})).execute()
        until(lambda: state(f"{parent}/jobs/once") == "FAILED", "the policy")
        events = tasks.get(name=f"{parent}/jobs/once/taskGroups/group0/tasks/0").execute()["status"]["statusEvents"]
        assert len([e for e in events if "taskExecution" in e]) == 1
        refused(jobs.cancel(name=bad, body={}), 400, "finished")

        operations = locations.operations()
        operation = jobs.delete(name=bad).execute()["name"]
        refused(jobs.get(name=bad), 404)
        refused(tasks.get(name=f"{bad}/taskGroups/group0/tasks/0"), 404)
        assert operations.get(name=operation).execute()["done"]
        assert operation in [o["name"] for o in operations.list(name=parent).execute()["operations"]]
        operations.cancel(name=operation, body={}).execute()
        operations.delete(name=operation).execute()
        refused(operations.get(name=operation), 404)


@linux
def test_cancel_and_time_limit(tmp_path, parent):
    for mcle in emulator(tmp_path):
        jobs = api(mcle.url).jobs()

        def state(of):
            return jobs.get(name=f"{parent}/jobs/{of}").execute()["status"]["state"]

        jobs.create(parent=parent, jobId="long", body=job("busybox-sleep", 3)).execute()
        until(lambda: state("long") == "RUNNING", "running")
        jobs.cancel(name=f"{parent}/jobs/long", body={}).execute()
        cancelled = jobs.get(name=f"{parent}/jobs/long").execute()["status"]
        assert cancelled["state"] == "CANCELLED"
        assert cancelled["taskGroups"]["group0"]["counts"] == {"FAILED": "2", "UNEXECUTED": "1"}

        jobs.create(parent=parent, jobId="slow",
                    body=job("busybox-sleep", task={"maxRunDuration": "1s"})).execute()
        until(lambda: state("slow") == "FAILED", "the time limit")
        task = jobs.taskGroups().tasks().get(name=f"{parent}/jobs/slow/taskGroups/group0/tasks/0").execute()
        assert task["status"]["statusEvents"][-1]["taskExecution"] == {"exitCode": 50005}
