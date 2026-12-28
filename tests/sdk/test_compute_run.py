# verifies(L2): gcp/run: projects.locations.services.create, projects.locations.services.patch, projects.locations.services.delete, projects.locations.services.setIamPolicy
# verifies(L2): gcp/run: projects.locations.jobs.create, projects.locations.jobs.get, projects.locations.jobs.list, projects.locations.jobs.patch, projects.locations.jobs.delete, projects.locations.jobs.run
# verifies(L2): gcp/run: projects.locations.jobs.executions.get, projects.locations.jobs.executions.list, projects.locations.jobs.executions.cancel, projects.locations.jobs.executions.delete
# verifies(L2): gcp/run: projects.locations.jobs.getIamPolicy, projects.locations.jobs.setIamPolicy, projects.locations.jobs.testIamPermissions
# verifies(L2): gcp/run: invoke.get, invoke.getRoot, invoke.post, invoke.postRoot, invoke.put, invoke.putRoot, invoke.patch, invoke.patchRoot, invoke.delete, invoke.deleteRoot
# verifies(L2): gcp/run: invoke.head, invoke.headRoot, invoke.options, invoke.optionsRoot
"""Cloud Run services and jobs over the stand-in container CLI."""
import json
import urllib.parse
import uuid

import pytest
from googleapiclient.errors import HttpError

from compute_fake import emulator, fetch, free_port, linux, until
from test_gcp_run import SPECS

pytestmark = linux


def run_api(url, token=None):
    import httplib2
    from googleapiclient.discovery import build_from_document
    from google.oauth2.credentials import Credentials
    from google_auth_httplib2 import AuthorizedHttp
    http = AuthorizedHttp(Credentials(token), http=httplib2.Http()) if token else httplib2.Http()
    doc = (SPECS / "run.v2.json").read_text()
    return build_from_document(doc, http=http, client_options={"api_endpoint": url + "/"}).projects().locations()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def parent():
    return f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"


def body(image, **container):
    return {"template": {"containers": [{"image": image, **container}]}}


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def test_a_service_answers_on_its_own_url(mcle):
    services, where, port = run_api(mcle.url).services(), parent(), free_port()
    made = services.create(parent=where, serviceId="web", body=body(
        "web:serve", ports=[{"containerPort": port}], env=[{"name": "GREETING", "value": "hi there"}],
        resources={"limits": {"memory": "256Mi", "cpu": "500m"}})).execute()["response"]
    host = urllib.parse.urlparse(made["uri"]).netloc
    assert host.endswith(".us-central1.run.app")

    status_, text = fetch(mcle.url, host, "/a?b=1", "POST", b"payload")
    assert status_ == 200, text
    got = json.loads(text)
    assert (got["method"], got["path"], got["body"]) == ("POST", "/a?b=1", "payload")
    assert got["env"]["GREETING"] == "hi there" and got["env"]["K_SERVICE"] == "web"
    assert got["env"]["PORT"] == str(port) and got["env"]["K_REVISION"].startswith("web-")
    for method in ("GET", "PUT", "PATCH", "DELETE"):
        for path in ("/", "/x"):
            assert fetch(mcle.url, host, path, method)[0] == 200, (method, path)
    for method in ("HEAD", "OPTIONS"):
        for path in ("/", "/x"):
            assert fetch(mcle.url, host, path, method)[0] == 200, (method, path)
    [run] = mcle.commands("run ")
    assert "--memory=256m" in run and "--security-opt=no-new-privileges" in run
    assert "hi there" not in "\n".join(mcle.commands()) and " -p " not in run

    # A new template is a new revision; other changes leave the instance running.
    name = f"{where}/services/web"
    services.patch(name=name, body={"description": "edited"}).execute()
    assert len(mcle.commands("run ")) == 1
    services.patch(name=name, body={"template": {"containers": [{"image": "web:serve", "ports": [{"containerPort": port}]}]}}).execute()
    until(lambda: len(mcle.commands("run ")) == 2, "the new revision")

    state = mcle.state()
    mcle.post("/_mcle/state/import", state)
    until(lambda: len(mcle.commands("run ")) == 3, "the service to run again after an import")
    assert fetch(mcle.url, host)[0] == 200

    services.delete(name=name).execute()
    assert fetch(mcle.url, host)[0] == 404
    until(lambda: len({c for ids in mcle.removed() for c in ids}) == 3, "every container removed")


def test_jobs_run_to_completion_fail_and_cancel(mcle):
    jobs, where = run_api(mcle.url).jobs(), parent()
    for name, image in (("good", "tool:exit-0"), ("bad", "tool:exit-2"), ("slow", "tool:1")):
        jobs.create(parent=where, jobId=name, body={"template": {
            "taskCount": 2, "template": {"maxRetries": 1, "containers": [{"image": image}]}}}).execute()
    assert len(jobs.list(parent=where).execute()["jobs"]) == 3
    jobs.patch(name=f"{where}/jobs/good", body={"labels": {"a": "b"}}).execute()
    assert jobs.get(name=f"{where}/jobs/good").execute()["labels"] == {"a": "b"}
    executions = jobs.executions()

    def start(job):
        return jobs.run(name=f"{where}/jobs/{job}", body={}).execute()["response"]["name"]

    def finished(name):
        return until(lambda: (e := executions.get(name=name).execute()).get("completionTime") and e,
                     "the execution to finish")

    done = finished(start("good"))
    assert done["succeededCount"] == 2 and done["failedCount"] == 0
    assert done["conditions"][0]["state"] == "CONDITION_SUCCEEDED"
    failed = finished(start("bad"))
    assert failed["failedCount"] == 2 and failed["conditions"][0]["state"] == "CONDITION_FAILED"
    # Two tasks, each tried twice.
    assert len([r for r in mcle.commands("run ") if r.endswith("tool:exit-2")]) == 4

    slow = start("slow")
    executions.cancel(name=slow, body={}).execute()
    assert finished(slow)["cancelledCount"] == 2
    assert status(executions.cancel(name=slow, body={})) == 400
    assert [e["name"] for e in executions.list(parent=f"{where}/jobs/slow").execute()["executions"]] == [slow]
    executions.delete(name=slow).execute()
    assert status(executions.get(name=slow)) == 404
    for job in ("good", "bad", "slow"):
        jobs.delete(name=f"{where}/jobs/{job}").execute()


@pytest.mark.parametrize("extra", [
    {"volumes": [{"name": "v"}]},
    {"containers": [{"image": "i", "volumeMounts": [{"name": "v", "mountPath": "/h"}]}]},
    {"vpcAccess": {"connector": "c"}},
])
def test_what_reaches_past_the_container_is_refused(mcle, extra):
    services, where = run_api(mcle.url).services(), parent()
    template = {"containers": [{"image": "i"}], **extra}
    assert status(services.create(parent=where, serviceId="bad", body={"template": template})) == 400
    assert status(services.get(name=f"{where}/services/bad")) == 404
    assert mcle.commands("run ") == []


def test_without_sidecars_a_service_is_a_record(mcle, tmp_path):
    from conftest import start
    server = start()
    try:
        api, where = run_api(next(server)), parent()
        made = api.services().create(parent=where, serviceId="web", body=body("i")).execute()["response"]
        assert "uri" not in made
        api.jobs().create(parent=where, jobId="j", body={"template": {"template": {"containers": [{"image": "i"}]}}}).execute()
        with pytest.raises(HttpError) as e:
            api.jobs().run(name=f"{where}/jobs/j", body={}).execute()
        assert e.value.resp.status == 501 and b"--sidecars" in e.value.content
    finally:
        next(server, None)


def test_iam_on_services_jobs_and_acting_as_an_account(tmp_path):
    import requests
    from test_gcp_iam_limits import token
    for mcle in emulator(tmp_path, {"MCLE_IAM": "enforce"}):
        url, project = mcle.url, "projects/act"
        where = f"{project}/locations/us-central1"
        admin = run_api(url)
        for n in ("a", "b"):
            admin.services().create(parent=where, serviceId=n, body=body("web:serve", ports=[{"containerPort": free_port()}])).execute()
        admin.jobs().create(parent=where, jobId="j", body={"template": {"template": {"containers": [{"image": "tool:exit-0"}]}}}).execute()

        who = "deployer@act.iam.gserviceaccount.com"
        owner = "owner@act.iam.gserviceaccount.com"
        runner = run_api(url, token(url, who))
        builder = run_api(url, token(url, owner))
        as_builder = {"Authorization": f"Bearer {token(url, owner)}"}
        account = "app-runner@act.iam.gserviceaccount.com"
        as_account = {"template": {"serviceAccount": account, "containers": [{"image": "web:1"}]}}
        hosts = {n: urllib.parse.urlparse(admin.services().get(name=f"{where}/services/{n}").execute()["uri"]).netloc
                 for n in "ab"}

        made = requests.post(f"{url}/v1/{project}/serviceAccounts", json={"accountId": "app-runner"})
        assert made.status_code == 200, made.text
        ok = requests.post(f"{url}/v1/{project}:setIamPolicy", json={"policy": {"bindings": [
            {"role": "roles/run.developer", "members": [f"serviceAccount:{who}"]},
            {"role": "roles/owner", "members": [f"serviceAccount:{owner}"]}]}})
        assert ok.status_code == 200, ok.text
        runner.services().create(parent=where, serviceId="plain", body=body("web:1")).execute()
        # Running as an account needs actAs on it, which the developer role does not give.
        assert status(runner.services().create(parent=where, serviceId="mine", body=as_account)) == 403
        builder.services().create(parent=where, serviceId="mine", body=as_account).execute()

        # A deny policy wins over the grant.
        deny = requests.post(
            f"{url}/v2/policies/cloudresourcemanager.googleapis.com%2Fprojects%2Fact/denypolicies",
            params={"policyId": "no-acting"}, headers={**as_builder, "x-goog-api-client": "test"}, json={"rules": [{"denyRule": {
                "deniedPrincipals": [f"principal://iam.googleapis.com/projects/-/serviceAccounts/{owner}"],
                "deniedPermissions": ["iam.googleapis.com/serviceAccounts.actAs"]}}]})
        assert deny.status_code == 200, deny.text
        assert status(builder.services().create(parent=where, serviceId="again", body=as_account)) == 403
        other = "projects/elsewhere/locations/us-central1"
        assert status(runner.jobs().run(name=f"{other}/jobs/j", body={})) == 403
        builder.jobs().run(name=f"{where}/jobs/j", body={}).execute()

        # The invoker role on one service does not open its sibling.
        builder.services().setIamPolicy(resource=f"{where}/services/a", body={"policy": {"bindings": [
            {"role": "roles/run.invoker", "members": ["allUsers"]}]}}).execute()
        assert fetch(url, hosts["a"])[0] == 200
        assert fetch(url, hosts["b"])[0] == 403
