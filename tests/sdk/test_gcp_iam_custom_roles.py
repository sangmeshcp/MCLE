# A custom role grants its `includedPermissions` under `--iam enforce`.
# verifies(L2): gcp/pubsub: projects.topics.get, projects.topics.publish
# verifies(L1): gcp/iam: projects.roles.create, projects.roles.patch, projects.roles.delete
# verifies(L1): gcp/iam: organizations.roles.create, organizations.roles.get, organizations.roles.list
# verifies(L1): gcp/iam: organizations.roles.patch, organizations.roles.delete
import base64

import pytest
import requests

from conftest import start

P = "projects/roles"
ORG = "organizations/123"
# An owner of the project. Organizations take no policy, so calls about their roles are judged on
# the project `?project=` names. `x-goog-api-client` is what routes a bare `/v1/organizations/`
# path to Google Cloud.
ADMIN = "e30." + base64.urlsafe_b64encode(b'{"email":"admin@example.com"}').decode().rstrip("=") + "."
AS_ADMIN = {"authorization": f"Bearer {ADMIN}", "x-goog-api-client": "test"}
IN_P = {"project": "roles"}
OWNER = {"role": "roles/owner", "members": ["serviceAccount:admin@example.com"]}


def ok(r):
    r.raise_for_status()
    return r.json()


@pytest.fixture
def url():
    server = start({"MCLE_IAM": "enforce"})
    base = next(server)
    try:
        yield base
    finally:
        next(server, None)


def define(url, parent, permissions, sandbox="default", **role):
    return ok(requests.post(f"{url}/v1/{parent}/roles", headers={"x-mcle-sandbox": sandbox, **AS_ADMIN}, params=IN_P,
                            json={"roleId": "reader", "role": {"includedPermissions": permissions, **role}}))


def bind(url, role, sandbox="default"):
    """A topic, then `role` for every caller. Policies come last: they turn enforcement on."""
    head = {"x-mcle-sandbox": sandbox, **AS_ADMIN}
    ok(requests.put(f"{url}/v1/{P}/topics/t", json={}, headers=head))
    ok(requests.post(f"{url}/v1/{P}:setIamPolicy", headers=head, json={
        "policy": {"bindings": [OWNER, {"role": role, "members": ["allUsers"]}]}}))


def get(url, sandbox="default"):
    return requests.get(f"{url}/v1/{P}/topics/t", headers={"x-mcle-sandbox": sandbox}).status_code


def publish(url):
    return requests.post(f"{url}/v1/{P}/topics/t:publish", json={"messages": [{"data": "eA=="}]}).status_code


@pytest.mark.parametrize("parent", [P, ORG])
def test_custom_role_grants_what_it_includes(url, parent):
    name = f"{parent}/roles/reader"
    define(url, parent, ["pubsub.topics.get"])
    bind(url, name)
    assert get(url) == 200
    assert publish(url) == 403
    ok(requests.patch(f"{url}/v1/{name}", params={"updateMask": "stage", **IN_P}, headers=AS_ADMIN,
                      json={"stage": "DISABLED"}))
    assert get(url) == 403


@pytest.mark.parametrize("parent", [P, ORG])
def test_patching_and_deleting_a_role_take_effect(url, parent):
    name = f"{parent}/roles/reader"
    define(url, parent, [])
    bind(url, name)
    assert get(url) == 403
    ok(requests.patch(f"{url}/v1/{name}", params={"updateMask": "includedPermissions", **IN_P}, headers=AS_ADMIN,
                      json={"includedPermissions": ["pubsub.topics.get"]}))
    assert get(url) == 200
    ok(requests.delete(f"{url}/v1/{name}", headers=AS_ADMIN, params=IN_P))
    assert get(url) == 403


def test_organization_roles_can_be_read(url):
    define(url, ORG, ["pubsub.topics.get"])
    name = f"{ORG}/roles/reader"
    assert ok(requests.get(f"{url}/v1/{name}", headers=AS_ADMIN, params=IN_P))["name"] == name
    assert [r["name"] for r in ok(requests.get(f"{url}/v1/{ORG}/roles", headers=AS_ADMIN, params=IN_P))["roles"]] == [name]


def test_another_projects_role_grants_nothing(url):
    define(url, "projects/elsewhere", ["pubsub.topics.get"])
    bind(url, "projects/elsewhere/roles/reader")
    assert get(url) == 403


def test_roles_belong_to_their_sandbox(url):
    ok(requests.post(f"{url}/_mcle/sandboxes", json={"id": "other"}))
    define(url, P, ["pubsub.topics.get"])
    bind(url, f"{P}/roles/reader")
    bind(url, f"{P}/roles/reader", sandbox="other")
    assert get(url) == 200
    assert get(url, "other") == 403
