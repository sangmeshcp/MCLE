# verifies(L2): ibm/codeengine: create_app, update_app, delete_app, create_job_run, get_job_run, list_job_runs, delete_job_run
# verifies(L2): ibm/codeengine: invoke_function_get, invoke_function_post
"""Code Engine apps and job runs over the stand-in container CLI."""
import json
import urllib.parse

import pytest
import requests
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2

from compute_fake import emulator, fetch, free_port, linux, until
from test_ibm_iam_resources import CE, bearer

pytestmark = linux


def client(url):
    c = CodeEngineV2(authenticator=IAMAuthenticator("any-api-key", url=url))
    c.set_service_url(f"{url}/v2")
    c.set_default_headers({"Host": CE})
    return c


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def app(c, project, name, image="icr.io/ns/web:serve", **kw):
    return c.create_app(project_id=project, name=name, image_reference=image, **kw).get_result()


def test_an_app_answers_on_its_endpoint(mcle):
    c, port = client(mcle.url), free_port()
    pid = c.create_project(name="p").get_result()["id"]
    made = app(c, pid, "web", image_port=port, scale_memory_limit="1G",
               run_env_variables=[{"type": "literal", "name": "MODE", "value": "a b"}])
    host = urllib.parse.urlparse(made["endpoint"]).netloc
    status, text = fetch(mcle.url, host, "/a?x=1", "POST", b"hi")
    assert status == 200, text
    got = json.loads(text)
    assert (got["path"], got["body"], got["env"]["MODE"], got["env"]["CE_APP"]) == ("/a?x=1", "hi", "a b", "web")
    assert got["env"]["PORT"] == str(port)
    [run] = mcle.commands("run ")
    assert "--security-opt=no-new-privileges" in run and "--memory=953m" in run
    assert "a b" not in "\n".join(mcle.commands()) and " -p " not in run

    c.update_app(project_id=pid, name="web", if_match="*", app={"run_env_variables": [
        {"type": "literal", "name": "MODE", "value": "c"}]})
    until(lambda: len(mcle.commands("run ")) == 2, "the new revision")
    until(lambda: '"MODE": "c"' in fetch(mcle.url, host)[1], "the new value")
    state = mcle.state()
    mcle.post("/_mcle/state/import", state)
    until(lambda: len(mcle.commands("run ")) == 3, "the app to run again after an import")
    c.delete_app(project_id=pid, name="web")
    until(lambda: len({i for ids in mcle.removed() for i in ids}) == 3, "every container removed")


def test_job_runs_succeed_fail_and_are_deleted(mcle):
    c = client(mcle.url)
    pid = c.create_project(name="p").get_result()["id"]
    c.create_job(project_id=pid, name="good", image_reference="icr.io/ns/tool:exit-0", scale_array_spec="0-2")
    c.create_job(project_id=pid, name="bad", image_reference="icr.io/ns/tool:exit-1", scale_retry_limit=0)

    def finished(run):
        return until(lambda: (r := c.get_job_run(project_id=pid, name=run).get_result())["status"]
                     in ("completed", "failed") and r, "the run to finish")

    good = c.create_job_run(project_id=pid, job_name="good").get_result()
    done = finished(good["name"])
    assert done["status"] == "completed" and done["status_details"]["succeeded"] == 3
    c.create_job_run(project_id=pid, job_name="bad", name="bad-1")
    assert finished("bad-1")["status"] == "failed"
    with pytest.raises(ApiException) as e:
        c.create_job_run(project_id=pid, job_name="bad", name="bad-1")
    assert e.value.code == 409
    assert [r["name"] for r in c.list_job_runs(project_id=pid, job_name="bad").get_result()["job_runs"]] == ["bad-1"]
    c.delete_job_run(project_id=pid, name="bad-1")
    with pytest.raises(ApiException) as e:
        c.get_job_run(project_id=pid, name="bad-1")
    assert e.value.code == 404
    for spec in ("0-4000000000", "5-1", "x"):
        with pytest.raises(ApiException) as e:
            c.create_job_run(project_id=pid, job_name="good", scale_array_spec=spec)
        assert e.value.code == 400
    c.delete_project(id=pid)


def test_what_reaches_past_the_container_is_refused(mcle):
    c = client(mcle.url)
    pid = c.create_project(name="p").get_result()["id"]
    with pytest.raises(ApiException) as e:
        app(c, pid, "bad", run_volume_mounts=[{"type": "secret", "mount_path": "/h", "reference": "s"}])
    assert e.value.code == 400
    with pytest.raises(ApiException) as e:
        c.get_app(project_id=pid, name="bad")
    assert e.value.code == 404
    assert mcle.commands("run ") == []


def test_without_sidecars_a_job_run_names_the_flag():
    from conftest import start
    server = start()
    try:
        c = client(next(server))
        pid = c.create_project(name="p").get_result()["id"]
        app(c, pid, "web")
        c.create_job(project_id=pid, name="j", image_reference="i")
        with pytest.raises(ApiException) as e:
            c.create_job_run(project_id=pid, job_name="j")
        assert e.value.code == 501 and "--sidecars" in e.value.message
    finally:
        next(server, None)


def test_iam_grants_one_project_and_not_its_sibling(tmp_path):
    from test_ibm_iam_resources import World
    for mcle in emulator(tmp_path):
        url = mcle.url
        w = World(url)
        a, b = w.ids["ce", "a"], w.ids["ce", "b"]
        for pid in (a, b):
            r = requests.post(f"{url}/v2/projects/{pid}/jobs", headers={**w.admin, "Host": CE},
                              json={"name": "j", "image_reference": "icr.io/ns/tool:exit-0"})
            assert r.status_code < 300, r.text
        w.policy({"serviceName": "codeengine", "serviceInstance": a}, role="Manager")
        headers = {**w.user, "Host": CE}

        def run(pid, name):
            return requests.post(f"{url}/v2/projects/{pid}/job_runs", headers=headers,
                                 json={"job_name": "j", "name": name})

        assert run(a, "one").status_code == 202
        assert run(b, "two").status_code == 403
        assert requests.get(f"{url}/v2/projects/{a}/job_runs/one", headers=headers).status_code == 200
        assert requests.get(f"{url}/v2/projects/{b}/job_runs", headers=headers).status_code == 403
        assert requests.delete(f"{url}/v2/projects/{b}/apps/web", headers=headers).status_code == 403


def test_env_from_config_maps_and_secrets(mcle):
    c, port = client(mcle.url), free_port()
    pid = c.create_project(name="p").get_result()["id"]
    c.create_config_map(project_id=pid, name="settings", data={"MODE": "from-map"})
    c.create_secret(project_id=pid, name="keys", format="generic", data={"token": "from-secret"})
    made = app(c, pid, "web", image_port=port, run_env_variables=[
        {"type": "config_map_full_reference", "reference": "settings", "prefix": "CFG_"},
        {"type": "secret_key_reference", "reference": "keys", "key": "token", "name": "TOKEN"}])
    status, text = fetch(mcle.url, urllib.parse.urlparse(made["endpoint"]).netloc)
    assert status == 200, text
    env = json.loads(text)["env"]
    assert (env["CFG_MODE"], env["TOKEN"]) == ("from-map", "from-secret")
    # The app keeps the references, not the values.
    stored = c.get_app(project_id=pid, name="web").get_result()["run_env_variables"]
    assert stored[1]["type"] == "secret_key_reference" and "value" not in stored[1]
    with pytest.raises(ApiException) as e:
        app(c, pid, "bad", run_env_variables=[{"type": "secret_full_reference", "reference": "none"}])
    assert e.value.code == 400
    c.delete_app(project_id=pid, name="web")
