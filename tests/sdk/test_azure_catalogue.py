# verifies(L1): azure/search: Services_CreateOrUpdate, Services_Get, Services_Update, Services_Delete, Services_ListBySubscription, Services_ListByResourceGroup, Services_CheckNameAvailability, AdminKeys_Get, AdminKeys_Regenerate, QueryKeys_Create, QueryKeys_Delete, QueryKeys_ListBySearchService
# verifies(L1): azure/logic: Workflows_CreateOrUpdate, Workflows_Get, Workflows_Update, Workflows_Delete, Workflows_ListBySubscription, Workflows_ListByResourceGroup, Workflows_Enable, Workflows_Disable
# verifies(L1): azure/datafactory: Factories_CreateOrUpdate, Factories_Get, Factories_Update, Factories_Delete, Factories_List, Factories_ListByResourceGroup, Pipelines_CreateOrUpdate, Pipelines_Get, Pipelines_Delete, Pipelines_ListByFactory, LinkedServices_CreateOrUpdate, LinkedServices_Get, LinkedServices_Delete, LinkedServices_ListByFactory, Datasets_CreateOrUpdate, Datasets_Get, Datasets_Delete, Datasets_ListByFactory, DataFlows_CreateOrUpdate, DataFlows_Get, DataFlows_Delete, DataFlows_ListByFactory, Triggers_CreateOrUpdate, Triggers_Get, Triggers_Delete, Triggers_ListByFactory, IntegrationRuntimes_CreateOrUpdate, IntegrationRuntimes_Get, IntegrationRuntimes_Update, IntegrationRuntimes_Delete, IntegrationRuntimes_ListByFactory, Triggers_Start, Triggers_Stop, ManagedVirtualNetworks_ListByFactory
# verifies(L1): azure/synapse: Workspaces_CreateOrUpdate, Workspaces_Get, Workspaces_Update, Workspaces_Delete, Workspaces_List, Workspaces_ListByResourceGroup, SqlPools_Get, SqlPools_Update, SqlPools_Delete, SqlPools_Create, SqlPools_ListByWorkspace, BigDataPools_CreateOrUpdate, BigDataPools_Get, BigDataPools_Update, BigDataPools_Delete, BigDataPools_ListByWorkspace, IpFirewallRules_CreateOrUpdate, IpFirewallRules_Get, IpFirewallRules_Delete, IpFirewallRules_ListByWorkspace, SqlPools_Pause, SqlPools_Resume, WorkspaceManagedIdentitySqlControlSettings_Get, WorkspaceManagedIdentitySqlControlSettings_CreateOrUpdate, SqlPoolTransparentDataEncryptions_Get, SqlPoolGeoBackupPolicies_Get
"""AI Search, Logic Apps, Data Factory and Synapse through the resource management SDK's generic
resources (their own management SDKs are not test dependencies), with allow and deny cases."""
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.mgmt.resource.resources import ResourceManagementClient

from azure_iam import Enforced, holder, https  # noqa: F401
from test_azure_arm_resources import SUB, _Bearer, _UnusedCredential


class Arm:
    """One resource group, addressed by provider paths."""

    def __init__(self, url):
        self.url = url
        self.client = ResourceManagementClient(
            _UnusedCredential(), SUB, base_url=url, authentication_policy=_Bearer())
        self.group = "rg-" + uuid.uuid4().hex[:8]
        self.client.resource_groups.create_or_update(self.group, {"location": "eastus"})
        self.root = f"/subscriptions/{SUB}/resourceGroups/{self.group}/providers"

    def put(self, path, version, body):
        return self.client.resources.begin_create_or_update_by_id(
            f"{self.root}/{path}", api_version=version, parameters=body).result()

    def get(self, path, version):
        return self.client.resources.get_by_id(f"{self.root}/{path}", api_version=version)

    def delete(self, path, version):
        self.client.resources.begin_delete_by_id(f"{self.root}/{path}", api_version=version).result()

    def call(self, method, path, version, **kw):
        return requests.request(method, f"{self.url}{self.root}/{path}?api-version={version}",
                                headers={"authorization": "Bearer t"}, timeout=30, **kw)


def refused(call, code):
    with pytest.raises(HttpResponseError) as e:
        call()
    assert e.value.error.code == code, e.value.error


def test_search_service_and_keys(mcle):
    arm, version = Arm(mcle), "2025-05-01"
    name = "srch" + uuid.uuid4().hex[:8]
    path = f"Microsoft.Search/searchServices/{name}"
    check = lambda: requests.post(f"{mcle}/subscriptions/{SUB}/providers/Microsoft.Search/checkNameAvailability"
                                  f"?api-version={version}", json={"name": name, "type": "searchServices"},
                                  headers={"authorization": "Bearer t"}, timeout=30).json()
    assert check()["isNameAvailable"]
    made = arm.put(path, version, {"location": "eastus", "sku": {"name": "basic"}})
    assert made.properties["provisioningState"] == "succeeded" and made.properties["replicaCount"] == 1
    assert not check()["isNameAvailable"]
    refused(lambda: arm.put(path, version, {"location": "eastus", "sku": {"name": "standard"}}),
            "InvalidRequestContent")
    arm.put(path, version, {"location": "eastus", "sku": {"name": "basic"}, "properties": {"replicaCount": 2}})
    assert arm.get(path, version).properties["replicaCount"] == 2
    assert "primaryKey" not in str(arm.get(path, version).as_dict())

    keys = arm.call("POST", f"{path}/listAdminKeys", version).json()
    assert keys["primaryKey"] != keys["secondaryKey"]
    changed = arm.call("POST", f"{path}/regenerateAdminKey/primary", version).json()
    assert changed["primaryKey"] != keys["primaryKey"] and changed["secondaryKey"] == keys["secondaryKey"]
    assert arm.call("POST", f"{path}/listAdminKeys", version).json() == changed
    key = arm.call("POST", f"{path}/createQueryKey/web", version).json()
    listed = arm.call("POST", f"{path}/listQueryKeys", version).json()["value"]
    assert [k["name"] for k in listed] == [None, "web"]
    assert arm.call("DELETE", f"{path}/deleteQueryKey/{key['key']}", version).status_code == 200
    assert arm.call("DELETE", f"{path}/deleteQueryKey/{key['key']}", version).status_code == 404

    arm.delete(path, version)
    with pytest.raises(ResourceNotFoundError):
        arm.get(path, version)
    arm.put(path, version, {"location": "eastus", "sku": {"name": "basic"}})
    assert arm.call("POST", f"{path}/listAdminKeys", version).json()["primaryKey"] != changed["primaryKey"]


def test_logic_workflow(mcle):
    arm, version = Arm(mcle), "2019-05-01"
    path = "Microsoft.Logic/workflows/flow"
    refused(lambda: arm.put(path, version, {"location": "eastus", "properties": {}}), "InvalidRequestContent")
    definition = {"contentVersion": "1.0.0.0", "triggers": {}, "actions": {}}
    made = arm.put(path, version, {"location": "eastus", "properties": {"definition": definition}})
    assert made.properties["state"] == "Enabled" and made.properties["definition"] == definition
    assert arm.call("POST", f"{path}/disable", version).status_code == 200
    assert arm.get(path, version).properties["state"] == "Disabled"
    arm.call("POST", f"{path}/enable", version).raise_for_status()
    assert arm.get(path, version).properties["createdTime"] == made.properties["createdTime"]
    assert arm.call("POST", f"{path}/triggers/manual/listCallbackUrl", version).status_code >= 400
    arm.delete(path, version)


def test_data_factory(mcle):
    arm, version = Arm(mcle), "2018-06-01"
    factory = f"Microsoft.DataFactory/factories/adf{uuid.uuid4().hex[:8]}"
    refused(lambda: arm.put(f"{factory}/pipelines/p", version, {"properties": {}}), "ParentResourceNotFound")
    arm.put(factory, version, {"location": "eastus"})
    children = {
        "linkedservices/store": {"type": "AzureBlobStorage", "typeProperties": {"connectionString": "c"}},
        "datasets/in": {"type": "Binary", "linkedServiceName": {"referenceName": "store"}},
        "dataflows/flow": {"type": "MappingDataFlow"},
        "pipelines/copy": {"activities": []},
        "integrationRuntimes/ir": {"type": "SelfHosted"},
        "triggers/nightly": {"type": "ScheduleTrigger", "typeProperties": {"recurrence": {"frequency": "Day"}}},
    }
    for child, properties in children.items():
        arm.put(f"{factory}/{child}", version, {"properties": properties})
        assert arm.get(f"{factory}/{child}", version).name == child.split("/")[1]
        listed = arm.call("GET", f"{factory}/{child.split('/')[0]}", version).json()["value"]
        assert [v["name"] for v in listed] == [child.split("/")[1]]
    refused(lambda: arm.put(f"{factory}/datasets/untyped", version, {"properties": {}}), "BadRequest")
    trigger = f"{factory}/triggers/nightly"
    arm.call("POST", f"{trigger}/start", version).raise_for_status()
    assert arm.get(trigger, version).properties["runtimeState"] == "Started"
    arm.put(trigger, version, {"properties": children["triggers/nightly"]})
    assert arm.get(trigger, version).properties["runtimeState"] == "Started"
    arm.call("POST", f"{trigger}/stop", version).raise_for_status()
    assert arm.get(trigger, version).properties["runtimeState"] == "Stopped"
    assert arm.call("GET", f"{factory}/managedVirtualNetworks", version).json() == {"value": []}
    assert arm.call("POST", f"{factory}/triggers/none/start", version).status_code == 404
    assert arm.call("POST", f"{factory}/pipelines/copy/createRun", version, json={}).status_code >= 400
    for child in children:
        arm.delete(f"{factory}/{child}", version)
    arm.put(f"{factory}/pipelines/copy", version, {"properties": {"activities": []}})
    arm.delete(factory, version)
    arm.put(factory, version, {"location": "eastus"})
    assert arm.call("GET", f"{factory}/pipelines", version).json()["value"] == []


def test_synapse_workspace_and_pools(mcle):
    arm, version = Arm(mcle), "2021-06-01"
    name = "syn" + uuid.uuid4().hex[:8]
    workspace = f"Microsoft.Synapse/workspaces/{name}"
    made = arm.put(workspace, version, {"location": "eastus", "properties": {
        "sqlAdministratorLogin": "admin", "sqlAdministratorLoginPassword": "P@ssw0rd-1234"}})
    assert made.properties["connectivityEndpoints"]["dev"] == f"https://{name}.dev.azuresynapse.net"
    assert "sqlAdministratorLoginPassword" not in made.properties
    pool = f"{workspace}/sqlPools/pool"
    arm.put(pool, version, {"location": "eastus", "sku": {"name": "DW100c"}})
    arm.call("POST", f"{pool}/pause", version).raise_for_status()
    assert arm.get(pool, version).properties["status"] == "Paused"
    arm.call("POST", f"{pool}/resume", version).raise_for_status()
    assert arm.get(pool, version).properties["status"] == "Online"
    tde = arm.call("GET", f"{pool}/transparentDataEncryption/current", version).json()
    assert tde["properties"] == {"status": "Disabled"}
    backup = arm.call("GET", f"{pool}/geoBackupPolicies/Default", version).json()
    assert backup["properties"] == {"state": "Enabled"}
    control = f"{workspace}/managedIdentitySqlControlSettings/default"
    grant = {"properties": {"grantSqlControlToManagedIdentity": {"desiredState": "Enabled"}}}
    arm.call("PUT", control, version, json=grant).raise_for_status()
    state = arm.call("GET", control, version).json()["properties"]["grantSqlControlToManagedIdentity"]
    assert state["actualState"] == "Enabled"
    spark = f"{workspace}/bigDataPools/spark"
    arm.put(spark, version, {"location": "eastus", "properties": {"nodeSize": "Small", "nodeCount": 3}})
    assert arm.get(spark, version).properties["nodeCount"] == 3
    rule = f"{workspace}/firewallRules/all"
    arm.put(rule, version, {"properties": {"startIpAddress": "0.0.0.0", "endIpAddress": "255.255.255.255"}})
    assert arm.get(rule, version).properties["endIpAddress"] == "255.255.255.255"
    refused(lambda: arm.put(rule, version, {"properties": {}}), "InvalidFirewallRule")
    for path in [pool, spark, rule, workspace]:
        arm.delete(path, version)


TYPES = [
    ("Microsoft.Search/searchServices/s{}", "2025-05-01", {"location": "eastus", "sku": {"name": "basic"}}),
    ("Microsoft.Logic/workflows/w{}", "2019-05-01", {"location": "eastus", "properties": {"definition": {}}}),
    ("Microsoft.DataFactory/factories/f{}", "2018-06-01", {"location": "eastus"}),
    ("Microsoft.Synapse/workspaces/y{}", "2021-06-01", {"location": "eastus"}),
]


def test_allow_and_deny(https, monkeypatch):
    admin = holder(https, monkeypatch, "Contributor", ResourceManagementClient)
    reader = holder(https, monkeypatch, "Reader", ResourceManagementClient)
    suffix = uuid.uuid4().hex[:8]
    with Enforced(https[0]):
        for pattern, version, body in TYPES:
            path = f"/subscriptions/{SUB}/resourceGroups/scoped/providers/{pattern.format(suffix)}"
            admin.resources.begin_create_or_update_by_id(path, api_version=version, parameters=body).result()
            assert reader.resources.get_by_id(path, api_version=version).name.endswith(suffix)
            for call in [lambda: reader.resources.begin_delete_by_id(path, api_version=version),
                         lambda: reader.resources.begin_create_or_update_by_id(path, api_version=version, parameters=body)]:
                with pytest.raises(HttpResponseError) as e:
                    call().result()
                assert e.value.status_code == 403
