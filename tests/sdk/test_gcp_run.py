# verifies(L2): gcp/run: projects.locations.services.create, projects.locations.services.get, projects.locations.services.list, projects.locations.services.patch, projects.locations.services.delete
# verifies(L2): gcp/run: projects.locations.services.getIamPolicy, projects.locations.services.setIamPolicy, projects.locations.services.testIamPermissions
# verifies(L2): gcp/runv1: projects.locations.services.getIamPolicy, projects.locations.services.setIamPolicy, projects.locations.services.testIamPermissions
"""Cloud Run v2 services through the discovery client built from the vendored run/v2 document."""
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPECS = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api"


@pytest.fixture
def services(mcle):
    doc = (SPECS / "run.v2.json").read_text()
    svc = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    return svc.projects().locations().services()


def status(call):
    with pytest.raises(HttpError) as e:
        call.execute()
    return e.value.resp.status


def test_service_lifecycle(services):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    name = f"{parent}/services/web"
    body = {"template": {"containers": [{"image": "gcr.io/p/web:1"}]}}
    op = services.create(parent=parent, serviceId="web", body=body).execute()
    assert op["done"] is True and op["response"]["name"] == name

    got = services.get(name=name).execute()
    assert got["template"]["containers"][0]["image"] == "gcr.io/p/web:1"
    assert got["ingress"] == "INGRESS_TRAFFIC_ALL" and got["terminalCondition"]["state"] == "CONDITION_SUCCEEDED"
    assert status(services.create(parent=parent, serviceId="web", body=body)) == 409
    assert status(services.get(name=f"{parent}/services/missing")) == 404

    services.create(parent=parent, serviceId="api", body=body).execute()
    listed = services.list(parent=parent).execute()["services"]
    assert sorted(s["name"].rsplit("/", 1)[1] for s in listed) == ["api", "web"]

    services.patch(name=name, body={"description": "edited"}).execute()
    assert services.get(name=name).execute()["description"] == "edited"

    assert services.delete(name=f"{parent}/services/api").execute()["done"] is True
    assert status(services.get(name=f"{parent}/services/api")) == 404


def test_iam_policy(services):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    name = f"{parent}/services/svc"
    services.create(parent=parent, serviceId="svc", body={"template": {"containers": [{"image": "i"}]}}).execute()
    policy = {"bindings": [{"role": "roles/run.invoker", "members": ["allUsers"]}]}
    services.setIamPolicy(resource=name, body={"policy": policy}).execute()
    got = services.getIamPolicy(resource=name).execute()
    assert got["bindings"][0]["role"] == "roles/run.invoker"
    perms = services.testIamPermissions(resource=name, body={"permissions": ["run.services.get"]}).execute()
    assert "permissions" in perms or perms == {}


def test_v1_service_iam(mcle, services):
    doc = (SPECS / "run.v1.json").read_text()
    svc = build_from_document(doc, http=httplib2.Http(), client_options={"api_endpoint": mcle + "/"})
    v1 = svc.projects().locations().services()
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-east1"
    name = f"{parent}/services/legacy"
    services.create(parent=parent, serviceId="legacy", body={"template": {"containers": [{"image": "i"}]}}).execute()
    policy = {"bindings": [{"role": "roles/run.invoker", "members": ["user:a@example.test"]}]}
    v1.setIamPolicy(resource=name, body={"policy": policy}).execute()
    assert v1.getIamPolicy(resource=name).execute()["bindings"][0]["members"] == ["user:a@example.test"]
    v1.testIamPermissions(resource=name, body={"permissions": ["run.services.get"]}).execute()


def test_dry_run_is_refused_and_changes_nothing(services):
    parent = f"projects/p{uuid.uuid4().hex[:8]}/locations/us-central1"
    body = {"template": {"containers": [{"image": "us-docker.pkg.dev/cloudrun/container/hello"}]}}
    assert status(services.create(parent=parent, serviceId="dry", body=body, validateOnly=True)) == 400
    assert not services.list(parent=parent).execute().get("services")
