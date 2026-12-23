# verifies(L2): azure/arm: Deployments_CreateOrUpdate, Deployments_Get, Deployments_CheckExistence, Deployments_Delete
# verifies(L2): azure/arm: Deployments_ListByResourceGroup, Deployments_Validate, Deployments_WhatIf, Deployments_Cancel
# verifies(L2): azure/arm: Deployments_ExportTemplate, DeploymentOperations_List, DeploymentOperations_Get
"""Template deployments. The deployment client moved out of azure-mgmt-resource, so these go
through its generic resource operations, which reach the same routes."""
import json
import time
import urllib.request
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.rest import HttpRequest
from azure.mgmt.resource.resources import ResourceManagementClient

from conftest import start
from test_azure_keyvault_vaults import SUB, _Bearer, _UnusedCredential
from test_azure_rbac import clients, oid

API = "2021-04-01"
RG = "rg-deploy"


def connect(url):
    client = ResourceManagementClient(_UnusedCredential(), SUB, base_url=url, authentication_policy=_Bearer())
    client.endpoint = url
    return client


def arm(url):
    client = connect(url)
    client.resource_groups.create_or_update(RG, {"location": "westeurope", "tags": {"team": "a"}})
    return client


@pytest.fixture
def rm():
    for url in start():
        yield arm(url)


def path(name, *rest):
    return "/".join([f"/subscriptions/{SUB}/resourceGroups/{RG}/providers/Microsoft.Resources/deployments/{name}", *rest])


def operations_path(name, *rest):
    """Operations are listed on a route without the provider namespace."""
    return "/".join([f"/subscriptions/{SUB}/resourceGroups/{RG}/deployments/{name}/operations", *rest])


def send(client, method, url, body=None):
    request = HttpRequest(method, client.endpoint + f"{url}?api-version={API}", json=body)
    return client.resources._client.send_request(request)


def deployment(template, mode="Incremental", parameters=None):
    return {"properties": {"mode": mode, "template": template, "parameters": parameters or {}}}


def deploy(client, name, template, **kw):
    """Starts a deployment and waits for the SDK's poller."""
    done = client.resources.begin_create_or_update_by_id(path(name), api_version=API,
                                                         parameters=deployment(template, **kw),
                                                         polling_interval=0.05).result()
    return done.properties


def template(*resources, **sections):
    return {"$schema": "https://schema.management.azure.com/schemas/2019-04-01/deploymentTemplate.json#",
            "contentVersion": "1.0.0.0", "resources": list(resources), **sections}


def resource(type_, name, **kw):
    return {"type": type_, "apiVersion": "2023-01-01", "name": name, **kw}


STORAGE = resource("Microsoft.Storage/storageAccounts", "[variables('account')]",
                   location="[resourceGroup().location]", sku={"name": "Standard_LRS"}, kind="StorageV2",
                   tags={"env": "[parameters('env')]", "team": "[resourceGroup().tags.team]"},
                   properties={"minimumTlsVersion": "TLS1_2"})
CONTAINER = resource("Microsoft.Storage/storageAccounts/blobServices/containers",
                     "[format('{0}/default/{1}', variables('account'), 'data')]",
                     dependsOn=["[resourceId('Microsoft.Storage/storageAccounts', variables('account'))]"],
                     properties={"publicAccess": "None"})
QUEUES = resource("Microsoft.ServiceBus/namespaces/queues", "[format('{0}/q{1}', variables('bus'), copyIndex())]",
                  copy={"name": "queues", "count": "[parameters('queues')]"},
                  dependsOn=["[variables('bus')]"], properties={"maxDeliveryCount": "[add(5, copyIndex())]"})

APP = template(
    STORAGE, CONTAINER,
    resource("Microsoft.ServiceBus/namespaces", "[variables('bus')]", location="westeurope",
             sku={"name": "Standard"}, properties={}),
    QUEUES,
    resource("Microsoft.ManagedIdentity/userAssignedIdentities", "who", location="westeurope",
             condition="[equals(parameters('env'), 'prod')]"),
    resource("Microsoft.KeyVault/vaults", "[variables('vault')]", location="westeurope", properties={
        "tenantId": "[subscription().tenantId]", "sku": {"family": "A", "name": "standard"},
        "accessPolicies": [],
        "vaultUri": "[reference(variables('account')).primaryEndpoints.blob]"}),
    parameters={"env": {"type": "string", "allowedValues": ["dev", "prod"], "defaultValue": "dev"},
                "queues": {"type": "int", "defaultValue": 2},
                "secret": {"type": "securestring", "defaultValue": "[uniqueString('x')]"}},
    variables={"account": "[concat('st', uniqueString(resourceGroup().id))]",
               "bus": "[concat('bus-', parameters('env'))]", "vault": "kv-deploy"},
    outputs={"endpoint": {"type": "string", "value": "[reference(variables('account')).primaryEndpoints.blob]"},
             "id": {"type": "string", "value": "[resourceId('Microsoft.Storage/storageAccounts', variables('account'))]"},
             "hidden": {"type": "securestring", "value": "[parameters('secret')]"}},
)


def names(client):
    return sorted(r.name for r in client.resources.list_by_resource_group(RG))


def test_deployment_creates_real_resources(rm):
    done = deploy(rm, "app", APP)
    assert done["provisioningState"] == "Succeeded", done
    account = done["outputs"]["id"]["value"].rsplit("/", 1)[1]
    assert account.startswith("st") and len(account) == 15
    assert "value" not in done["outputs"]["hidden"] and "value" not in done["parameters"]["secret"]
    assert done["outputs"]["endpoint"]["value"].startswith("http")
    got = rm.resources.get_by_id(done["outputs"]["id"]["value"], api_version="2023-01-01")
    assert got.tags == {"env": "dev", "team": "a"} and got.location == "westeurope"
    assert names(rm) == sorted([account, "bus-dev", "kv-deploy"])
    base = f"/subscriptions/{SUB}/resourceGroups/{RG}/providers"
    queue = rm.resources.get_by_id(f"{base}/Microsoft.ServiceBus/namespaces/bus-dev/queues/q1", api_version=API)
    assert queue.properties["maxDeliveryCount"] == 6
    assert rm.resources.get_by_id(
        f"{base}/Microsoft.Storage/storageAccounts/{account}/blobServices/default/containers/data", api_version=API)

    assert send(rm, "HEAD", path("app")).status_code == 204
    listed = send(rm, "GET", path("x").rsplit("/", 1)[0]).json()["value"]
    assert [d["name"] for d in listed] == ["app"]
    operations = send(rm, "GET", operations_path("app")).json()["value"]
    assert len(operations) == 6 and all(o["properties"]["provisioningState"] == "Succeeded" for o in operations)
    one = send(rm, "GET", operations_path("app", operations[0]["operationId"])).json()
    assert one["operationId"] == operations[0]["operationId"]
    exported = send(rm, "POST", path("app", "exportTemplate")).json()["template"]
    assert exported["variables"]["vault"] == "kv-deploy"

    # A redeploy puts every resource again and removes none.
    rm.resources.begin_delete_by_id(f"{base}/Microsoft.KeyVault/vaults/kv-deploy", api_version=API).result()
    assert deploy(rm, "app", APP, parameters={"queues": {"value": 0}})["provisioningState"] == "Succeeded"
    assert "kv-deploy" in names(rm)
    assert rm.resources.get_by_id(f"{base}/Microsoft.ServiceBus/namespaces/bus-dev/queues/q1", api_version=API)

    assert send(rm, "DELETE", path("app")).status_code == 204
    assert send(rm, "HEAD", path("app")).status_code == 404
    assert account in names(rm)


@pytest.mark.parametrize("bad,reason", [
    (resource("Microsoft.Compute/virtualMachines", "vm"), "virtualMachines"),
    (resource("Microsoft.Storage/storageAccounts", "a", plan={}), "'plan'"),
    (resource("Microsoft.Storage/storageAccounts", "[listKeys('a', '1')]"), "listkeys"),
    (resource("Microsoft.Storage/storageAccounts", "a", properties={"x": "[environment()]"}), "environment"),
    (resource("Microsoft.Storage/storageAccounts", "a", properties={"x": "[reference('other').id]"}), "reference"),
    (resource("Microsoft.Storage/storageAccounts", "../../../other"), "name"),
    (resource("Microsoft.Storage/storageAccounts", "a", copy={"name": "c", "count": 2, "mode": "serial"}), "mode"),
    (resource("Microsoft.Resources/deployments", "n", properties={"templateLink": {"uri": "http://x"}}), "template"),
    (resource("Microsoft.Resources/deployments", "n", properties={
        "expressionEvaluationOptions": {"scope": "inner"},
        "template": template(resource("Microsoft.Compute/disks", "d"))}), "disks"),
], ids=["type", "member", "function", "runtime", "reference", "name", "serial", "link", "nested"])
def test_unsupported_templates_create_nothing(rm, bad, reason):
    good = resource("Microsoft.ManagedIdentity/userAssignedIdentities", "first", location="westeurope")
    with pytest.raises(HttpResponseError) as e:
        deploy(rm, "bad", template(good, bad))
    assert e.value.status_code == 400 and reason in str(e.value), str(e.value)
    assert names(rm) == [] and send(rm, "HEAD", path("bad")).status_code == 404
    refused = send(rm, "POST", path("bad", "validate"), deployment(template(good, bad)))
    assert refused.status_code == 400


def test_validate_what_if_and_complete_mode(rm):
    one = template(resource("Microsoft.ManagedIdentity/userAssignedIdentities", "keep", location="westeurope"))
    checked = send(rm, "POST", path("v", "validate"), deployment(one))
    assert checked.json()["properties"]["provisioningState"] == "Succeeded" and names(rm) == []
    assert deploy(rm, "v", template(resource(
        "Microsoft.ManagedIdentity/userAssignedIdentities", "stray", location="westeurope")))
    changes = send(rm, "POST", path("v", "whatIf"), deployment(one, mode="Complete")).json()
    assert sorted((c["resourceId"].rsplit("/", 1)[1], c["changeType"])
                  for c in changes["properties"]["changes"]) == [("keep", "Create"), ("stray", "Delete")]
    assert names(rm) == ["stray"]
    assert deploy(rm, "v", one, mode="Complete")["provisioningState"] == "Succeeded"
    assert names(rm) == ["keep"]


def test_messaging_types(rm):
    done = deploy(rm, "m", template(
        resource("Microsoft.ServiceBus/namespaces", "b", location="westeurope"),
        resource("Microsoft.ServiceBus/namespaces/topics", "b/t", dependsOn=["b"], properties={}),
        resource("Microsoft.ServiceBus/namespaces/topics/subscriptions", "b/t/s", dependsOn=["b/t"],
                 properties={"maxDeliveryCount": 3}),
        resource("Microsoft.EventHub/namespaces", "h", location="westeurope", sku={"name": "Standard"}),
        resource("Microsoft.EventHub/namespaces/eventhubs", "h/e", dependsOn=["h"],
                 properties={"partitionCount": 2})))
    assert done["provisioningState"] == "Succeeded", done
    base = f"/subscriptions/{SUB}/resourceGroups/{RG}/providers"
    sub = rm.resources.get_by_id(f"{base}/Microsoft.ServiceBus/namespaces/b/topics/t/subscriptions/s", api_version=API)
    assert sub.properties["maxDeliveryCount"] == 3
    hub = rm.resources.get_by_id(f"{base}/Microsoft.EventHub/namespaces/h/eventhubs/e", api_version=API)
    assert hub.properties["partitionCount"] == 2


FUNCTIONS = {
    "[add(1, 2)]": 3, "[sub(5, 2)]": 3, "[mul(2, 3)]": 6, "[div(7, 2)]": 3, "[mod(7, 2)]": 1,
    "[and(true(), false())]": False, "[or(false(), true())]": True, "[not(false())]": True,
    "[equals('a', 'a')]": True, "[greater(2, 1)]": True, "[greaterOrEquals(1, 1)]": True,
    "[less(2, 1)]": False, "[lessOrEquals(1, 1)]": True, "[if(true(), 'y', 'n')]": "y",
    "[base64('hi')]": "aGk=", "[bool('True')]": True, "[int('4')]": 4, "[string(4)]": "4",
    "[coalesce(null(), 'b')]": "b", "[concat('a', 'b')]": "ab",
    "[concat(createArray(1), createArray(2))]": [1, 2], "[contains('abc', 'b')]": True,
    "[createObject('k', 1)]": {"k": 1}, "[empty('')]": True, "[first('abc')]": "a", "[last('abc')]": "c",
    "[length(createArray(1, 2))]": 2, "[format('{0}-{1}', 'a', 1)]": "a-1",
    "[join(createArray('a', 'b'), '.')]": "a.b", "[split('a.b', '.')]": ["a", "b"],
    "[json('{\"a\": 1}').a]": 1, "[replace('aa', 'a', 'b')]": "bb", "[substring('abcd', 1, 2)]": "bc",
    "[toLower('A')]": "a", "[toUpper('a')]": "A", "[trim(' a ')]": "a",
    "[union(createObject('a', 1), createObject('b', 2))]": {"a": 1, "b": 2},
    "[length(guid('x'))]": 36, "[deployment().name]": "fn", "[resourceGroup().name]": RG,
    "[subscription().subscriptionId]": SUB, "[createArray(1, 2)[1]]": 2, "[[literal]": "[literal]",
}


def test_functions_evaluate(rm):
    kinds = {bool: "bool", int: "int", str: "string", list: "array", dict: "object"}
    outputs = {f"o{i}": {"type": kinds[type(v)], "value": k} for i, (k, v) in enumerate(FUNCTIONS.items())}
    done = deploy(rm, "fn", template(outputs=outputs))
    got = {k: done["outputs"][f"o{i}"].get("value") for i, k in enumerate(FUNCTIONS)}
    assert got == FUNCTIONS


def test_nested_deployments_pass_outputs_up(rm):
    inner = template(
        resource("Microsoft.ManagedIdentity/userAssignedIdentities", "[parameters('n')]", location="westeurope"),
        parameters={"n": {"type": "string"}},
        outputs={"made": {"type": "string", "value": "[parameters('n')]"}})
    outer = template(
        resource("Microsoft.Resources/deployments", "child", properties={
            "mode": "Incremental", "expressionEvaluationOptions": {"scope": "inner"},
            "template": inner, "parameters": {"n": {"value": "[variables('who')]"}}}),
        variables={"who": "from-parent"},
        outputs={"child": {"type": "string", "value": "[reference('child').outputs.made.value]"}})
    done = deploy(rm, "parent", outer)
    assert done["outputs"]["child"]["value"] == "from-parent", done
    assert names(rm) == ["from-parent"]
    # A deployment that nests itself is refused as still running, not repeated.
    again = template(resource("Microsoft.Resources/deployments", "loop", properties={
        "mode": "Incremental", "template": template()}))
    with pytest.raises(HttpResponseError):
        deploy(rm, "loop", again)


def fault(url, **rule):
    req = urllib.request.Request(f"{url}/_mcle/faults", data=json.dumps(rule).encode(), method="POST")
    urllib.request.urlopen(req)


def test_a_failure_stops_the_deployment_and_is_reported():
    server = start()
    url = next(server)
    try:
        client = arm(url)
        fault(url, cloud="azure", op="Namespaces_CreateOrUpdate", error={"code": "Boom", "status": 400}, times=1)
        bus = template(
            resource("Microsoft.ManagedIdentity/userAssignedIdentities", "first", location="westeurope"),
            resource("Microsoft.ServiceBus/namespaces", "bus", location="westeurope", dependsOn=["first"]),
            resource("Microsoft.ServiceBus/namespaces/queues", "bus/q", dependsOn=["bus"]))
        with pytest.raises(HttpResponseError):
            deploy(client, "f", bus)
        state = send(client, "GET", path("f")).json()["properties"]
        assert state["provisioningState"] == "Failed" and "Boom" in state["error"]["details"][0]["message"]
        # ARM does not roll back.
        assert names(client) == ["first"]
        operations = send(client, "GET", operations_path("f")).json()["value"]
        assert sorted(o["properties"]["provisioningState"] for o in operations) == ["Failed", "Succeeded"]
        assert deploy(client, "f", bus)["provisioningState"] == "Succeeded"
        assert names(client) == ["bus", "first"]
    finally:
        next(server, None)


def test_cancel_and_resume_after_state_import():
    server = start()
    url = next(server)
    try:
        client = arm(url)
        slow = template(
            resource("Microsoft.ServiceBus/namespaces", "bus", location="westeurope"),
            resource("Microsoft.ManagedIdentity/userAssignedIdentities", "after", location="westeurope",
                     dependsOn=["bus"]))
        fault(url, cloud="azure", op="Namespaces_CreateOrUpdate", latency_ms=1500, times=1)
        send(client, "PUT", path("c"), deployment(slow))
        assert send(client, "GET", path("c")).json()["properties"]["provisioningState"] == "Running"
        assert send(client, "PUT", path("c"), deployment(slow)).status_code == 409
        assert send(client, "DELETE", path("c")).status_code == 409
        assert send(client, "POST", path("c", "cancel")).status_code == 204
        settle(client, "c", "Canceled")
        assert "after" not in names(client)
        assert send(client, "POST", path("c", "cancel")).status_code == 409

        fault(url, cloud="azure", op="Namespaces_CreateOrUpdate", latency_ms=1500, times=1)
        send(client, "PUT", path("r"), deployment(slow))
        snapshot = urllib.request.urlopen(f"{url}/_mcle/state/export").read()
    finally:
        next(server, None)
    server = start()
    url = next(server)
    try:
        urllib.request.urlopen(urllib.request.Request(f"{url}/_mcle/state/import", data=snapshot, method="POST"))
        client = connect(url)
        settle(client, "r", "Succeeded")
        assert names(client) == ["after", "bus"]
    finally:
        next(server, None)


def settle(client, name, state):
    deadline = time.time() + 20
    while (got := send(client, "GET", path(name)).json()["properties"]["provisioningState"]) == "Running":
        assert time.time() < deadline
        time.sleep(0.02)
    assert got == state, send(client, "GET", path(name)).json()


def test_enforce_a_deployment_can_do_no_more_than_its_caller(tmp_path, monkeypatch):
    for url in start():
        bundle = tmp_path / "ca.pem"
        bundle.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        https = url.replace("http://", "https://")
        monkeypatch.setenv("REQUESTS_CA_BUNDLE", str(bundle))
        _, admin_auth, admin = clients(https, monkeypatch, str(bundle), "admin-app")
        admin.resource_groups.create_or_update(RG, {"location": "westeurope"})
        scope = f"/subscriptions/{SUB}/resourceGroups/{RG}"
        cred, _, limited = clients(https, monkeypatch, str(bundle), "limited-app")
        limited.endpoint = https
        role = str(uuid.uuid4())
        made = admin_auth.role_definitions.create_or_update(scope, role, {
            "role_name": "deployer", "assignable_scopes": [scope], "permissions": [{"actions": [
                "*/read", "Microsoft.Resources/deployments/*",
                "Microsoft.ManagedIdentity/userAssignedIdentities/write"]}]})
        admin_auth.role_assignments.create(
            scope, str(uuid.uuid4()), {"role_definition_id": made.id, "principal_id": oid(cred)})
        requests.post(f"{url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

        both = template(
            resource("Microsoft.ManagedIdentity/userAssignedIdentities", "allowed", location="westeurope"),
            resource("Microsoft.ServiceBus/namespaces", "denied", location="westeurope", dependsOn=["allowed"]))
        with pytest.raises(HttpResponseError):
            deploy(limited, "d", both)
        state = send(limited, "GET", path("d")).json()["properties"]
        assert "AuthorizationFailed" in state["error"]["details"][0]["message"], state
        assert names(limited) == ["allowed"]

        nobody = clients(https, monkeypatch, str(bundle), "other-app")[2]
        nobody.endpoint = https
        with pytest.raises(HttpResponseError) as e:
            deploy(nobody, "n", both)
        assert e.value.status_code == 403
