# verifies(L2): azure/containerinstance: ContainerGroups_CreateOrUpdate, ContainerGroups_Get, ContainerGroups_Update, ContainerGroups_Delete, ContainerGroups_List, ContainerGroups_ListByResourceGroup
# verifies(L2): azure/containerinstance: ContainerGroups_Start, ContainerGroups_Stop, ContainerGroups_Restart, Containers_ListLogs
# verifies(L2): azure/containerinstance: invoke.get, invoke.getRoot, invoke.post, invoke.postRoot, invoke.put, invoke.putRoot, invoke.patch, invoke.patchRoot, invoke.delete, invoke.deleteRoot
# verifies(L1): azure/containerinstance: McleCheckAssignIdentity
"""Container Instances over the stand-in container CLI, with the ARM generic resource client."""
import json
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError
from azure.mgmt.resource.resources import ResourceManagementClient

from compute_fake import emulator, fetch, free_port, linux, until
from test_azure_containerapps_apps import SUB, _Bearer, _UnusedCredential

pytestmark = linux
RG = f"/subscriptions/{SUB}/resourceGroups/rg-aci"
GROUPS = f"{RG}/providers/Microsoft.ContainerInstance/containerGroups"
API = "2023-05-01"
BEARER = {"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}


@pytest.fixture
def mcle(tmp_path):
    yield from emulator(tmp_path)


def client(url):
    c = ResourceManagementClient(_UnusedCredential(), SUB, base_url=url, authentication_policy=_Bearer())
    c.resource_groups.create_or_update("rg-aci", {"location": "eastus"})
    return c.resources


def group(image="web:serve", port=None, label=None, policy="Always", container=None, **properties):
    env = [{"name": "PORT", "value": str(port or 80)}, {"name": "KEY", "secureValue": "very-secret"}]
    p = {"osType": "Linux", "restartPolicy": policy, "containers": [{"name": "main", "properties": {
        "image": image, "environmentVariables": env,
        "resources": {"requests": {"cpu": 1, "memoryInGB": 0.5}}, **(container or {})}}], **properties}
    if label:
        p["ipAddress"] = {"type": "Public", "dnsNameLabel": label, "ports": [{"port": port}]}
    return {"location": "eastus", "properties": p}


def put(c, name, body):
    return c.begin_create_or_update_by_id(f"{GROUPS}/{name}", api_version=API, parameters=body).result()


def get(c, name):
    return c.get_by_id(f"{GROUPS}/{name}", api_version=API)


def action(url, name, verb):
    r = requests.post(f"{url}{GROUPS}/{name}/{verb}", params={"api-version": API}, headers=BEARER)
    assert r.status_code == 204, r.text


def logs(url, name):
    r = requests.get(f"{url}{GROUPS}/{name}/containers/main/logs", params={"api-version": API}, headers=BEARER)
    assert r.status_code == 200, r.text
    return r.json()["content"]


def test_a_public_group_answers_and_stops_and_restarts(mcle):
    c, port = client(mcle.url), free_port()
    made = put(c, "web", group(port=port, label="hello"))
    host = made.properties["ipAddress"]["fqdn"]
    assert host == "hello.eastus.azurecontainer.io"
    assert "secureValue" not in json.dumps(made.properties)
    status, text = fetch(mcle.url, host, "/a", "POST", b"body")
    assert status == 200, text
    assert json.loads(text)["env"]["KEY"] == "very-secret"
    for method in ("GET", "PUT", "PATCH", "DELETE"):
        for path in ("/", "/x"):
            assert fetch(mcle.url, host, path, method)[0] == 200, (method, path)
    [run] = mcle.commands("run ")
    assert "--memory=512m" in run and "--security-opt=no-new-privileges" in run
    assert "very-secret" not in "\n".join(mcle.commands())
    assert get(c, "web").properties["instanceView"]["state"] == "Running"
    until(lambda: "args " in logs(mcle.url, "web"), "the log")

    action(mcle.url, "web", "stop")
    assert fetch(mcle.url, host)[0] == 404
    assert get(c, "web").properties["instanceView"]["state"] == "Stopped"
    action(mcle.url, "web", "start")
    assert fetch(mcle.url, host)[0] == 200
    action(mcle.url, "web", "restart")
    until(lambda: len(mcle.commands("run ")) == 3, "the restart")
    c.begin_update_by_id(f"{GROUPS}/web", api_version=API, parameters={"tags": {"a": "b"}}).result()
    assert get(c, "web").tags == {"a": "b"} and len(mcle.commands("run ")) == 3
    listed = requests.get(f"{mcle.url}{GROUPS}", params={"api-version": API}, headers=BEARER).json()
    assert [g["name"] for g in listed["value"]] == ["web"]
    everywhere = requests.get(f"{mcle.url}/subscriptions/{SUB}/providers/Microsoft.ContainerInstance/containerGroups",
                              params={"api-version": API}, headers=BEARER).json()
    assert [g["name"] for g in everywhere["value"]] == ["web"]

    mcle.post("/_mcle/state/import", mcle.state())
    until(lambda: len(mcle.commands("run ")) == 4, "the group to run again after an import")
    c.begin_delete_by_id(f"{GROUPS}/web", api_version=API).result()
    assert fetch(mcle.url, host)[0] == 404
    until(lambda: len({i for ids in mcle.removed() for i in ids}) == 4, "every container removed")


def test_a_group_that_runs_once_ends(mcle):
    c = client(mcle.url)
    put(c, "ok", group("tool:exit-0", policy="Never"))
    put(c, "bad", group("tool:exit-2", policy="Never"))
    until(lambda: get(c, "ok").properties["instanceView"]["state"] == "Succeeded", "it to succeed")
    until(lambda: get(c, "bad").properties["instanceView"]["state"] == "Failed", "it to fail")


@pytest.mark.parametrize("change", [
    {"volumes": [{"name": "v", "emptyDir": {}}]},
    {"container": {"volumeMounts": [{"name": "v", "mountPath": "/h"}]}},
    {"container": {"securityContext": {"privileged": True}}},
    {"subnetIds": [{"id": "x"}]},
])
def test_what_reaches_past_the_container_is_refused(mcle, change):
    c = client(mcle.url)
    with pytest.raises(HttpResponseError) as e:
        put(c, "bad", group(**change))
    assert e.value.status_code == 400 and "MCLE does not run" in str(e.value)
    with pytest.raises(HttpResponseError):
        get(c, "bad")
    assert mcle.commands("run ") == []


def test_without_sidecars_a_group_names_the_flag():
    from conftest import start
    server = start()
    try:
        c = client(next(server))
        with pytest.raises(HttpResponseError) as e:
            put(c, "web", group())
        assert e.value.status_code == 501 and "--sidecars" in str(e.value)
    finally:
        next(server, None)


def test_rbac_on_a_group_its_sibling_identities_and_a_deny(tmp_path, monkeypatch):
    from test_azure_rbac import clients, oid
    for mcle in emulator(tmp_path):
        url = mcle.url
        client(url)
        bundle = tmp_path / "ca.pem"
        bundle.write_bytes(requests.get(f"{url}/_mcle/ca.pem").content)
        https = url.replace("http://", "https://")
        _, auth, _ = clients(https, monkeypatch, str(bundle), "admin-app")
        cred, _, resources = clients(https, monkeypatch, str(bundle), f"app-{uuid.uuid4().hex}")
        ids = {n: f"{RG}/providers/Microsoft.ManagedIdentity/userAssignedIdentities/{n}" for n in ("mine", "other")}

        def grant(scope, actions):
            role = str(uuid.uuid4())
            auth.role_definitions.create_or_update(f"/subscriptions/{SUB}", role, {
                "role_name": f"r{role[:8]}", "assignable_scopes": [f"/subscriptions/{SUB}"],
                "permissions": [{"actions": actions}]})
            auth.role_assignments.create(scope, str(uuid.uuid4()), {
                "role_definition_id": f"/subscriptions/{SUB}/providers/Microsoft.Authorization/roleDefinitions/{role}",
                "principal_id": oid(cred)})

        grant(f"{GROUPS}/web", ["Microsoft.ContainerInstance/containerGroups/*"])
        grant(ids["mine"], ["Microsoft.ManagedIdentity/userAssignedIdentities/assign/action"])
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

        def with_identity(n):
            return {**group(), "identity": {"type": "UserAssigned", "userAssignedIdentities": {ids[n]: {}}}}

        def forbidden(call):
            with pytest.raises(HttpResponseError) as e:
                call()
            return e.value.status_code == 403

        put(resources.resources, "web", with_identity("mine"))
        assert forbidden(lambda: put(resources.resources, "web", with_identity("other")))
        assert forbidden(lambda: put(resources.resources, "sibling", group()))
        assert forbidden(lambda: get(resources.resources, "sibling"))
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
        deny = requests.put(f"{url}{RG}/providers/Microsoft.Authorization/denyAssignments/{uuid.uuid4()}",
                            headers=BEARER, json={"properties": {
                                "denyAssignmentName": "no-delete", "permissions": [
                                    {"actions": ["Microsoft.ContainerInstance/containerGroups/delete"]}],
                                "principals": [{"id": "00000000-0000-0000-0000-000000000000",
                                                "type": "SystemDefined"}]}})
        assert deny.status_code < 300, deny.text
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
        assert get(resources.resources, "web").name == "web"
        assert forbidden(lambda: resources.resources.begin_delete_by_id(f"{GROUPS}/web", api_version=API).result())
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()
