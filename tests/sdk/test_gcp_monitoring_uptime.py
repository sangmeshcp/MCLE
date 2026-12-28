# verifies(L2): gcp/monitoring: projects.uptimeCheckConfigs.create, projects.uptimeCheckConfigs.get, projects.uptimeCheckConfigs.list, projects.uptimeCheckConfigs.patch, projects.uptimeCheckConfigs.delete
# verifies(L2): gcp/monitoring: projects.groups.create, projects.groups.get, projects.groups.list, projects.groups.update, projects.groups.delete
# verifies(L2): gcp/monitoring: projects.snoozes.create, projects.snoozes.get, projects.snoozes.list, projects.snoozes.patch
# verifies(L2): gcp/monitoring: services.create, services.get, services.list, services.patch, services.delete
# verifies(L2): gcp/monitoring: services.serviceLevelObjectives.create, services.serviceLevelObjectives.get, services.serviceLevelObjectives.list, services.serviceLevelObjectives.patch, services.serviceLevelObjectives.delete
"""Uptime checks, groups, snoozes, services and SLOs through the discovery client."""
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
    return build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})


@pytest.fixture
def parent():
    return "projects/p" + uuid.uuid4().hex[:8]


def check(res, parent, body, list_key, list_arg="parent", create_arg="parent", update="patch", delete=True, **create):
    name = res.create(**{create_arg: parent}, body=body, **create).execute()["name"]
    assert name.startswith(parent + "/")
    assert res.get(name=name).execute()["displayName"] == body["displayName"]
    assert [i["name"] for i in res.list(**{list_arg: parent}).execute()[list_key]] == [name]
    changed = {**body, "displayName": "changed"}
    kwargs = {"updateMask": "displayName"} if update == "patch" else {}
    getattr(res, update)(name=name, body=changed, **kwargs).execute()
    assert res.get(name=name).execute()["displayName"] == "changed"
    if delete:
        res.delete(name=name).execute()
        with pytest.raises(HttpError) as e:
            res.get(name=name).execute()
        assert e.value.resp.status == 404
    return name


def test_uptime_checks_groups_and_snoozes(api, parent):
    projects = api.projects()
    check(projects.uptimeCheckConfigs(), parent, {"displayName": "web", "timeout": "10s"}, "uptimeCheckConfigs")
    check(projects.groups(), parent, {"displayName": "g", "filter": "resource.type=\"gce_instance\""}, "group",
          list_arg="name", create_arg="name", update="update")
    check(projects.snoozes(), parent, {"displayName": "quiet"}, "snoozes", delete=False)
    with pytest.raises(HttpError) as e:
        projects.uptimeCheckConfigs().create(parent=parent, body={}).execute()
    assert e.value.resp.status == 400


def test_services_and_slos(api, parent):
    services = api.services()
    name = check(services, parent, {"displayName": "shop", "custom": {}}, "services", delete=False, serviceId="shop")
    check(services.serviceLevelObjectives(), name, {"displayName": "99", "goal": 0.99}, "serviceLevelObjectives",
          serviceLevelObjectiveId="availability")
    services.delete(name=name).execute()
    with pytest.raises(HttpError) as e:
        services.serviceLevelObjectives().create(parent=name, body={"displayName": "x"}).execute()
    assert e.value.resp.status == 404
