# verifies(L2): ibm/containerregistry: create_namespace, list_namespaces, list_namespace_details, assign_namespace, delete_namespace
import uuid

import pytest
from ibm_cloud_sdk_core import ApiException
from ibm_cloud_sdk_core.authenticators import IAMAuthenticator
from ibm_container_registry.container_registry_v1 import ContainerRegistryV1


@pytest.fixture
def icr(mcle):
    c = ContainerRegistryV1(authenticator=IAMAuthenticator("any-api-key", url=mcle), account=uuid.uuid4().hex)
    c.set_service_url(mcle)
    c.set_default_headers({"Host": "us.icr.io"})
    return c


def test_namespace_lifecycle(icr):
    res = icr.create_namespace(name="team-alpha", x_auth_resource_group="rg-one")
    assert res.get_status_code() == 201
    created = res.get_result()
    assert created["namespace"] == "team-alpha" and created["crn"].startswith("crn:")
    icr.create_namespace(name="team_beta")

    assert sorted(icr.list_namespaces().get_result()) == ["team-alpha", "team_beta"]
    details = {d["name"]: d for d in icr.list_namespace_details().get_result()}
    assert set(details) == {"team-alpha", "team_beta"}
    assert details["team-alpha"]["crn"] == created["crn"] and details["team-alpha"]["resource_group"] == "rg-one"
    assert details["team-alpha"]["created_date"]

    again = icr.create_namespace(name="team-alpha").get_result()
    assert again["crn"] == created["crn"]

    assigned = icr.assign_namespace(x_auth_resource_group="rg-two", name="team-alpha").get_result()
    assert assigned["namespace"] == "team-alpha"
    moved = {d["name"]: d for d in icr.list_namespace_details().get_result()}
    assert moved["team-alpha"]["resource_group"] == "rg-two"

    icr.delete_namespace(name="team-alpha")
    assert icr.list_namespaces().get_result() == ["team_beta"]


def test_namespace_errors(icr):
    with pytest.raises(ApiException) as e:
        icr.create_namespace(name="ab")
    assert e.value.code == 400
    with pytest.raises(ApiException) as e:
        icr.create_namespace(name="Bad Name!")
    assert e.value.code == 400
    with pytest.raises(ApiException) as e:
        icr.assign_namespace(x_auth_resource_group="rg", name="missing-ns")
    assert e.value.code == 404
    with pytest.raises(ApiException) as e:
        icr.delete_namespace(name="missing-ns")
    assert e.value.code == 404
