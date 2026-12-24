# verifies(L2): azure/containerapps: ContainerApps_CreateOrUpdate, ContainerApps_Update, ContainerApps_Delete, ContainerApps_Start, ContainerApps_Stop
# verifies(L2): azure/containerapps: invoke.get, invoke.getRoot, invoke.post, invoke.postRoot, invoke.put, invoke.putRoot, invoke.patch, invoke.patchRoot, invoke.delete, invoke.deleteRoot
# verifies(L1): azure/containerapps: McleCheckAssignIdentity
"""Container apps over the stand-in container CLI."""
import json
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError
from azure.mgmt.appcontainers import ContainerAppsAPIClient

from compute_fake import emulator, fetch, free_port, linux, until
from test_azure_containerapps_apps import ENV_ID, SUB, _Bearer, _UnusedCredential
from test_azure_rbac import clients

pytestmark = linux
RG = f"/subscriptions/{SUB}/resourceGroups/rg-ca"


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def setup(url):
    from azure.mgmt.appcontainers.models import ManagedEnvironment
    from azure.mgmt.resource.resources import ResourceManagementClient
    kw = dict(base_url=url, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(
        "rg-ca", {"location": "eastus"})
    c = ContainerAppsAPIClient(_UnusedCredential(), SUB, **kw)
    c.managed_environments.begin_create_or_update("rg-ca", "app-env", ManagedEnvironment(location="eastus")).result()
    return c


def app(port, image="web:serve", external=True, extra=None, template=None, **top):
    return {"location": "eastus", "properties": {
        "managedEnvironmentId": ENV_ID,
        "configuration": {"ingress": {"external": external, "targetPort": port},
                          "secrets": [{"name": "s", "value": "very-secret"}]},
        "template": {"containers": [{"name": "main", "image": image, "env": [
            {"name": "PORT", "value": str(port)}, {"name": "TOKEN", "secretRef": "s"}],
            "resources": {"cpu": 0.25, "memory": "0.5Gi"}, **(extra or {})}], **(template or {})}}, **top}


def put(c, name, body):
    return c.container_apps.begin_create_or_update("rg-ca", name, body).result()


def test_an_app_answers_on_its_hostname_and_stops_and_starts(mcle):
    c, port = setup(mcle.url), free_port()
    made = put(c, "web", app(port))
    host = made.configuration.ingress.fqdn
    status, text = fetch(mcle.url, host, "/a", "POST", b"body")
    assert status == 200, text
    got = json.loads(text)
    assert (got["path"], got["body"], got["env"]["TOKEN"]) == ("/a", "body", "very-secret")
    assert got["env"]["CONTAINER_APP_NAME"] == "web"
    for method in ("GET", "PUT", "PATCH", "DELETE"):
        for path in ("/", "/x"):
            assert fetch(mcle.url, host, path, method)[0] == 200, (method, path)
    [run] = mcle.commands("run ")
    assert "--memory=512m" in run and "--security-opt=no-new-privileges" in run
    assert "very-secret" not in "\n".join(mcle.commands())

    c.container_apps.begin_stop("rg-ca", "web").result()
    assert fetch(mcle.url, host)[0] == 404
    c.container_apps.begin_start("rg-ca", "web").result()
    assert fetch(mcle.url, host)[0] == 200
    c.container_apps.begin_update("rg-ca", "web", {"location": "eastus", "tags": {"a": "b"}}).result()
    assert len(mcle.commands("run ")) == 2, "a tag is no new revision"

    state = mcle.state()
    mcle.post("/_mcle/state/import", state)
    until(lambda: len(mcle.commands("run ")) == 3, "the app to run again after an import")
    assert fetch(mcle.url, host)[0] == 200
    c.container_apps.begin_delete("rg-ca", "web").result()
    assert fetch(mcle.url, host)[0] == 404
    until(lambda: len({i for ids in mcle.removed() for i in ids}) == 3, "every container removed")


def test_internal_ingress_is_not_reachable_from_outside(mcle):
    c = setup(mcle.url)
    host = put(c, "inner", app(free_port(), external=False)).configuration.ingress.fqdn
    until(lambda: mcle.commands("run "), "the app to run")
    assert fetch(mcle.url, host)[0] == 404


@pytest.mark.parametrize("change", [
    {"extra": {"volumeMounts": [{"volumeName": "v", "mountPath": "/h"}]}},
    {"template": {"volumes": [{"name": "v", "storageType": "AzureFile"}]}},
    {"template": {"initContainers": [{"name": "i", "image": "i"}]}},
])
def test_what_reaches_past_the_container_is_refused(mcle, change):
    c = setup(mcle.url)
    with pytest.raises(HttpResponseError) as e:
        put(c, "bad", app(80, **change))
    assert e.value.status_code == 400 and "MCLE does not run" in str(e.value)
    assert list(c.container_apps.list_by_resource_group("rg-ca")) == []
    assert mcle.commands("run ") == []


def test_handing_an_identity_to_an_app_needs_the_right_to_assign_it(tmp_path, monkeypatch):
    for mcle in emulator(tmp_path):
        url = mcle.url
        setup(url)
        bundle = tmp_path / "ca.pem"
        bundle.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
        https = url.replace("http://", "https://")
        _, auth, _ = clients(https, monkeypatch, str(bundle), "admin-app")
        ids = {n: f"{RG}/providers/Microsoft.ManagedIdentity/userAssignedIdentities/{n}" for n in ("mine", "other")}
        cred, _, _ = clients(https, monkeypatch, str(bundle), f"app-{uuid.uuid4().hex}")
        from test_azure_rbac import oid
        who = oid(cred)

        def grant(scope, actions):
            role = str(uuid.uuid4())
            auth.role_definitions.create_or_update(f"/subscriptions/{SUB}", role, {
                "role_name": f"r{role[:8]}", "assignable_scopes": [f"/subscriptions/{SUB}"],
                "permissions": [{"actions": actions}]})
            auth.role_assignments.create(scope, str(uuid.uuid4()), {
                "role_definition_id": f"/subscriptions/{SUB}/providers/Microsoft.Authorization/roleDefinitions/{role}",
                "principal_id": who})

        grant(f"{RG}/providers/Microsoft.App/containerApps/web", ["Microsoft.App/containerApps/*"])
        grant(ids["mine"], ["Microsoft.ManagedIdentity/userAssignedIdentities/assign/action"])
        c = ContainerAppsAPIClient(cred, SUB, base_url=https, credential_scopes=["https://management.azure.com/.default"])
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

        def with_identity(n):
            return app(80, identity={"type": "UserAssigned", "userAssignedIdentities": {ids[n]: {}}})

        def forbidden(name, body):
            with pytest.raises(HttpResponseError) as e:
                put(c, name, body)
            return e.value.status_code == 403

        put(c, "web", with_identity("mine"))
        assert forbidden("web", with_identity("other")), "assigned a sibling identity"
        assert forbidden("sibling", app(80)), "wrote a sibling app"
        deny = requests.put(
            f"{url}{RG}/providers/Microsoft.Authorization/denyAssignments/{uuid.uuid4()}",
            headers={"Authorization": f"Bearer {cred.get_token('https://management.azure.com/.default').token}"},
            json={"properties": {"denyAssignmentName": "no-mine", "permissions": [
                {"actions": ["Microsoft.ManagedIdentity/userAssignedIdentities/assign/action"]}],
                "principals": [{"id": "00000000-0000-0000-0000-000000000000", "type": "SystemDefined"}]}})
        if deny.status_code >= 300:
            requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"})
            deny = requests.put(
                f"{url}{RG}/providers/Microsoft.Authorization/denyAssignments/{uuid.uuid4()}",
                headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."},
                json={"properties": {"denyAssignmentName": "no-mine", "permissions": [
                    {"actions": ["Microsoft.ManagedIdentity/userAssignedIdentities/assign/action"]}],
                    "principals": [{"id": "00000000-0000-0000-0000-000000000000", "type": "SystemDefined"}]}})
            requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"})
        assert deny.status_code < 300, deny.text
        assert forbidden("web", with_identity("mine")), "the deny assignment did not apply"
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"})
