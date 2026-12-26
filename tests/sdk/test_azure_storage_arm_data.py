# verifies(L2): azure/storage: Queue_Create, Queue_Get, Queue_Update, Queue_Delete, Queue_List
# verifies(L2): azure/storage: Table_Create, Table_Get, Table_Update, Table_Delete, Table_List
# verifies(L2): azure/functions: Kudu_ListDeployments, Kudu_ListDeploymentsUnprefixed
# verifies(L1): azure/appconfiguration: ConfigurationStores_GetDeleted
# verifies(L1): azure/keyvaultdata: VaultEndpoint
"""Queues and tables created through the resource provider are the data plane's, and the other
requests Terraform makes of an application's resources."""
import pytest
import requests
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.data.tables import TableClient
from azure.core.credentials import AzureNamedKeyCredential
from azure.mgmt.appconfiguration import AppConfigurationManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.storage import StorageManagementClient
from azure.storage.queue import QueueClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-armdata"
ACCOUNT = "armdataacct"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def arm(url):
    return dict(base_url=url, authentication_policy=_Bearer())


@pytest.fixture
def storage(mcle):
    ResourceManagementClient(_Unused(), SUB, **arm(mcle)).resource_groups.create_or_update(RG, {"location": "eastus"})
    client = StorageManagementClient(_Unused(), SUB, **arm(mcle))
    client.storage_accounts.begin_create(RG, ACCOUNT, {
        "location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    return client


def test_queues(storage, mcle):
    made = storage.queue.create(RG, ACCOUNT, "jobs", {"properties": {"metadata": {"team": "a"}}})
    assert made.id.endswith("/queueServices/default/queues/jobs") and made.metadata == {"team": "a"}
    key = storage.storage_accounts.list_keys(RG, ACCOUNT).keys_property[0].value
    data = QueueClient(f"http://{ACCOUNT}.queue.core.windows.net", "jobs",
                       credential={"account_name": ACCOUNT, "account_key": key}, proxies={"http": mcle})
    data.send_message("hello")
    assert [m.content for m in data.receive_messages()] == ["hello"]
    assert storage.queue.update(RG, ACCOUNT, "jobs", {"properties": {"metadata": {"team": "b"}}}).metadata == {"team": "b"}
    assert [q.name for q in storage.queue.list(RG, ACCOUNT)] == ["jobs"]
    storage.queue.delete(RG, ACCOUNT, "jobs")
    with pytest.raises(ResourceNotFoundError):
        storage.queue.get(RG, ACCOUNT, "jobs")


def test_tables(storage, mcle):
    made = storage.table.create(RG, ACCOUNT, "orders")
    assert made.table_name == "orders" and made.id.endswith("/tableServices/default/tables/orders")
    key = storage.storage_accounts.list_keys(RG, ACCOUNT).keys_property[0].value
    data = TableClient(f"http://{ACCOUNT}.table.core.windows.net", "orders",
                       credential=AzureNamedKeyCredential(ACCOUNT, key), proxies={"http": mcle})
    data.create_entity({"PartitionKey": "p", "RowKey": "1", "item": "coffee"})
    assert data.get_entity("p", "1")["item"] == "coffee"
    storage.table.create(RG, ACCOUNT, "orders")
    assert data.get_entity("p", "1")["item"] == "coffee"
    assert [t.name for t in storage.table.list(RG, ACCOUNT)] == ["orders"]
    storage.table.delete(RG, ACCOUNT, "orders")
    with pytest.raises(ResourceNotFoundError):
        storage.table.get(RG, ACCOUNT, "orders")


def test_probes(mcle):
    vault = requests.get(f"{mcle}/", headers={"Host": "probe.vault.azure.net"})
    assert vault.status_code == 401 and "vault.azure.net" in vault.headers["WWW-Authenticate"]
    stores = AppConfigurationManagementClient(_Unused(), SUB, **arm(mcle)).configuration_stores
    with pytest.raises(ResourceNotFoundError):
        stores.get_deleted("eastus", "gone")


def test_kudu_deployments(mcle):
    from test_azure_functions import make_app, package, PY_APP
    from azure.mgmt.web import WebSiteManagementClient

    name = make_app(WebSiteManagementClient(_Unused(), SUB, **arm(mcle)), "python")
    scm = {"Host": f"{name}.scm.azurewebsites.net", **{"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."}}
    assert requests.get(f"{mcle}/deployments", headers=scm).json() == []
    requests.post(f"{mcle}/api/zipdeploy", headers=scm,
                  data=package({"function_app.py": PY_APP, "host.json": '{"version": "2.0"}'})).raise_for_status()
    for path in ["/deployments", "/api/deployments"]:
        [only] = requests.get(f"{mcle}{path}", headers=scm).json()
        assert only["status"] == 4 and only["complete"] is True
