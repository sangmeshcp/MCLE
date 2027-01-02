# verifies(L2): gcp/servicedirectory: projects.locations.namespaces.create, projects.locations.namespaces.get, projects.locations.namespaces.list, projects.locations.namespaces.patch, projects.locations.namespaces.delete
# verifies(L2): gcp/servicedirectory: projects.locations.namespaces.getIamPolicy, projects.locations.namespaces.setIamPolicy, projects.locations.namespaces.testIamPermissions
# verifies(L2): gcp/servicedirectory: projects.locations.namespaces.services.create, projects.locations.namespaces.services.get, projects.locations.namespaces.services.list, projects.locations.namespaces.services.patch, projects.locations.namespaces.services.delete, projects.locations.namespaces.services.resolve
# verifies(L2): gcp/servicedirectory: projects.locations.namespaces.services.getIamPolicy, projects.locations.namespaces.services.setIamPolicy, projects.locations.namespaces.services.testIamPermissions
# verifies(L2): gcp/servicedirectory: projects.locations.namespaces.services.endpoints.create, projects.locations.namespaces.services.endpoints.get, projects.locations.namespaces.services.endpoints.list, projects.locations.namespaces.services.endpoints.patch, projects.locations.namespaces.services.endpoints.delete
"""Service Directory through Google's discovery client."""
import json
import pathlib
import uuid

import httplib2
import pytest
from googleapiclient.discovery import build_from_document
from googleapiclient.errors import HttpError

SPEC = pathlib.Path(__file__).resolve().parents[2] / "specs" / "gcp" / "api" / "servicedirectory.v1.json"


@pytest.fixture
def sd(mcle):
    options = {"api_endpoint": f"{mcle}/_gcp/servicedirectory/"}
    service = build_from_document(SPEC.read_text(), http=httplib2.Http(), client_options=options)
    return service.projects().locations().namespaces()


@pytest.fixture
def parent():
    return f"projects/sd{uuid.uuid4().hex[:8]}/locations/us-central1"


def refused(call, status, text=""):
    with pytest.raises(HttpError) as e:
        call.execute()
    body = json.loads(e.value.content)["error"]
    assert (e.value.resp.status, text in body["message"]) == (status, True), body


def test_register_and_resolve(sd, parent):
    namespace = sd.create(parent=parent, namespaceId="shop", body={"labels": {"env": "dev"}}).execute()["name"]
    assert namespace == f"{parent}/namespaces/shop"
    refused(sd.create(parent=parent, namespaceId="shop", body={}), 409)
    assert sd.get(name=namespace).execute()["uid"]
    sd.patch(name=namespace, updateMask="labels", body={"labels": {"env": "prod"}}).execute()
    assert [n["labels"] for n in sd.list(parent=parent).execute()["namespaces"]] == [{"env": "prod"}]

    services = sd.services()
    refused(services.create(parent=f"{parent}/namespaces/none", serviceId="web", body={}), 404)
    service = services.create(parent=namespace, serviceId="web", body={"annotations": {"owner": "a"}}).execute()["name"]
    assert services.get(name=service).execute()["annotations"] == {"owner": "a"}
    services.patch(name=service, updateMask="annotations", body={"annotations": {"owner": "b"}}).execute()
    assert [s["annotations"] for s in services.list(parent=namespace).execute()["services"]] == [{"owner": "b"}]

    endpoints = services.endpoints()
    refused(endpoints.create(parent=service, endpointId="a", body={"address": "nowhere"}), 400, "address")
    refused(endpoints.create(parent=service, endpointId="a", body={"port": 70000}), 400, "port")
    for name, address, zone in (("a", "10.0.0.1", "x"), ("b", "10.0.0.2", "y")):
        endpoints.create(parent=service, endpointId=name,
                         body={"address": address, "port": 80, "annotations": {"zone": zone}}).execute()
    assert len(endpoints.list(parent=service).execute()["endpoints"]) == 2
    endpoints.patch(name=f"{service}/endpoints/a", updateMask="port", body={"port": 8080}).execute()
    assert endpoints.get(name=f"{service}/endpoints/a").execute()["port"] == 8080

    resolved = services.resolve(name=service, body={}).execute()["service"]
    assert [(e["address"], e["port"]) for e in resolved["endpoints"]] == [("10.0.0.1", 8080), ("10.0.0.2", 80)]
    only = services.resolve(name=service, body={"endpointFilter": "annotations.zone=y"}).execute()["service"]
    assert [e["address"] for e in only["endpoints"]] == ["10.0.0.2"]
    refused(services.resolve(name=service, body={"endpointFilter": "port>1"}), 400, "filters")
    assert len(services.resolve(name=service, body={"maxEndpoints": 1}).execute()["service"]["endpoints"]) == 1

    for resource, collection in ((namespace, sd), (service, services)):
        asked = {"permissions": ["servicedirectory.namespaces.get"]}
        collection.testIamPermissions(resource=resource, body=asked).execute()
        policy = {"bindings": [{"role": "roles/servicedirectory.viewer", "members": ["user:a@example.com"]}]}
        collection.setIamPolicy(resource=resource, body={"policy": policy}).execute()
        assert collection.getIamPolicy(resource=resource, body={}).execute()["bindings"] == policy["bindings"]

    endpoints.delete(name=f"{service}/endpoints/b").execute()
    refused(endpoints.get(name=f"{service}/endpoints/b"), 404)
    services.delete(name=service).execute()
    refused(endpoints.get(name=f"{service}/endpoints/a"), 404)
    services.create(parent=namespace, serviceId="web", body={}).execute()
    assert "endpoints" not in endpoints.list(parent=service).execute() or not endpoints.list(
        parent=service).execute()["endpoints"]
    sd.delete(name=namespace).execute()
    refused(services.get(name=service), 404)
