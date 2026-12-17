# verifies(L2): ibm/codeengine: create_project, get_project, list_projects, delete_project
# verifies(L2): ibm/codeengine: create_app, get_app, list_apps, update_app, delete_app
# verifies(L2): ibm/codeengine: create_job, get_job, list_jobs, update_job, delete_job
import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_code_engine_sdk.code_engine_v2 import CodeEngineV2


@pytest.fixture
def ce(mcle):
    c = CodeEngineV2(authenticator=IAMAuthenticator("any-api-key", url=mcle))
    c.set_service_url(f"{mcle}/v2")
    c.set_default_headers({"Host": "api.us-south.codeengine.cloud.ibm.com"})
    return c


def test_projects(ce):
    p = ce.create_project(name="proj-a").get_result()
    assert p["name"] == "proj-a" and p["id"] and p["resource_type"] == "project_v2"
    assert ce.get_project(id=p["id"]).get_result()["name"] == "proj-a"
    ids = [x["id"] for x in ce.list_projects().get_result()["projects"]]
    assert p["id"] in ids
    ce.delete_project(id=p["id"])
    with pytest.raises(ApiException) as e:
        ce.get_project(id=p["id"])
    assert e.value.code == 404


def test_apps(ce):
    pid = ce.create_project(name="apps-proj").get_result()["id"]
    with pytest.raises(ApiException) as e:
        ce.create_app(project_id=pid, name="BAD NAME", image_reference="icr.io/ns/img:1")
    assert e.value.code == 400
    with pytest.raises(ApiException) as e:
        ce.create_app(project_id=pid, name="noimage", image_reference="")
    assert e.value.code == 400

    a = ce.create_app(project_id=pid, name="web", image_reference="icr.io/ns/web:1", image_port=8080,
                      run_env_variables=[{"type": "literal", "name": "MODE", "value": "a"}]).get_result()
    assert a["name"] == "web" and a["resource_type"] == "app_v2" and a["image_port"] == 8080
    assert a["status"] == "ready" and a["endpoint"].startswith("https://web.")
    with pytest.raises(ApiException) as e:
        ce.create_app(project_id=pid, name="web", image_reference="icr.io/ns/web:1")
    assert e.value.code == 409

    got = ce.get_app(project_id=pid, name="web")
    assert got.get_result()["id"] == a["id"] and got.get_headers()["etag"]
    assert [x["name"] for x in ce.list_apps(project_id=pid).get_result()["apps"]] == ["web"]

    with pytest.raises(ApiException) as e:
        ce.update_app(project_id=pid, name="web", if_match="stale", app={"image_reference": "icr.io/ns/web:2"})
    assert e.value.code == 412
    upd = ce.update_app(project_id=pid, name="web", if_match=got.get_headers()["etag"],
                        app={"image_reference": "icr.io/ns/web:2", "scale_max_instances": 5}).get_result()
    assert upd["image_reference"] == "icr.io/ns/web:2" and upd["scale_max_instances"] == 5
    assert upd["entity_tag"] != a["entity_tag"]
    assert upd["status_details"]["latest_ready_revision"] == "web-00002"

    ce.delete_app(project_id=pid, name="web")
    with pytest.raises(ApiException) as e:
        ce.get_app(project_id=pid, name="web")
    assert e.value.code == 404
    ce.delete_project(id=pid)


def test_jobs(ce):
    pid = ce.create_project(name="jobs-proj").get_result()["id"]
    j = ce.create_job(project_id=pid, name="batch", image_reference="icr.io/ns/batch:1",
                      run_commands=["echo", "hi"]).get_result()
    assert j["name"] == "batch" and j["resource_type"] == "job_v2" and j["run_commands"] == ["echo", "hi"]
    with pytest.raises(ApiException) as e:
        ce.create_job(project_id=pid, name="batch", image_reference="icr.io/ns/batch:1")
    assert e.value.code == 409

    got = ce.get_job(project_id=pid, name="batch")
    assert got.get_result()["id"] == j["id"]
    ce.create_job(project_id=pid, name="other", image_reference="icr.io/ns/o:1")
    assert sorted(x["name"] for x in ce.list_jobs(project_id=pid).get_result()["jobs"]) == ["batch", "other"]

    upd = ce.update_job(project_id=pid, name="batch", if_match=got.get_headers()["etag"],
                        job={"image_reference": "icr.io/ns/batch:2", "scale_retry_limit": 3}).get_result()
    assert upd["image_reference"] == "icr.io/ns/batch:2" and upd["scale_retry_limit"] == 3

    ce.delete_job(project_id=pid, name="batch")
    with pytest.raises(ApiException) as e:
        ce.get_job(project_id=pid, name="batch")
    assert e.value.code == 404
    ce.delete_project(id=pid)
