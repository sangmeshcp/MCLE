# verifies(L2): azure/storage: Queue_Create, Queue_Get, Queue_Update, Queue_Delete, Queue_List
# verifies(L2): azure/storage: Table_Create, Table_Get, Table_Update, Table_Delete, Table_List
# verifies(L2): azure/functions: Kudu_ListDeployments, Kudu_ListDeploymentsUnprefixed
# verifies(L1): azure/appconfiguration: ConfigurationStores_GetDeleted, ConfigurationStores_PurgeDeleted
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
RG_FUNCTIONS = "rg-functions"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def arm(url):
    return dict(base_url=url, authentication_policy=_Bearer())


def account_key(storage):
    listed = storage.storage_accounts.list_keys(RG, ACCOUNT)
    # Older SDKs name the field `keys`.
    return (getattr(listed, "keys_property", None) or listed.keys)[0].value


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
    key = account_key(storage)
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
    key = account_key(storage)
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
    assert vault.status_code == 401
    assert vault.headers["WWW-Authenticate"].endswith(' resource="https://vault.azure.net"')
    stores = AppConfigurationManagementClient(_Unused(), SUB, **arm(mcle)).configuration_stores
    with pytest.raises(ResourceNotFoundError):
        stores.get_deleted("eastus", "gone")
    stores.begin_purge_deleted("eastus", "gone").result()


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


def test_publishing_credentials_under_enforce(mcle):
    """A zip deploy signed with the site's publishing credentials needs no role; a wrong
    password is refused."""
    from azure.mgmt.web import WebSiteManagementClient
    from test_azure_functions import PY_APP, make_app, package

    web = WebSiteManagementClient(_Unused(), SUB, **arm(mcle))
    name = make_app(web, "python")
    creds = web.web_apps.begin_list_publishing_credentials(RG_FUNCTIONS, name).result()
    host = {"Host": f"{name}.scm.azurewebsites.net"}
    requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        body = package({"function_app.py": PY_APP, "host.json": '{"version": "2.0"}'})
        good = (creds.publishing_user_name, creds.publishing_password)
        assert requests.post(f"{mcle}/api/zipdeploy", headers=host, auth=good, data=body).status_code == 200
        assert requests.get(f"{mcle}/deployments", headers=host, auth=good).status_code == 200
        bad = (creds.publishing_user_name, "wrong")
        assert requests.get(f"{mcle}/deployments", headers=host, auth=bad).status_code == 401
    finally:
        requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "audit"})


def test_table_existence_and_vault_challenge_under_enforce(mcle):
    """Terraform asks for one table by name, and Key Vault clients need the sign-in challenge,
    not a denial, for their tokenless first request."""
    host = {"Host": "probeacct.table.core.windows.net", "Accept": "application/json;odata=nometadata"}
    # RBAC is judged only once a role assignment exists.
    scope = f"/subscriptions/{SUB}"
    reader = f"{scope}/providers/Microsoft.Authorization/roleDefinitions/acdd72a7-3385-48ef-bd42-f606fba81ae7"
    requests.put(f"{mcle}{scope}/providers/Microsoft.Authorization/roleAssignments/11111111-1111-1111-1111-111111111111",
                 params={"api-version": "2022-04-01"}, headers={"Authorization": "Bearer e30.eyJvaWQiOiJ0ZXN0In0."},
                 json={"properties": {"roleDefinitionId": reader, "principalId": "nobody"}}).raise_for_status()
    requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()
    try:
        vault = requests.get(f"{mcle}/secrets/db", headers={"Host": "probe.vault.azure.net"})
        assert vault.status_code == 401 and "Bearer" in vault.headers["WWW-Authenticate"]
    finally:
        requests.post(f"{mcle}/_mcle/iam/mode", json={"mode": "audit"})
    assert requests.get(f"{mcle}/Tables('none')", headers=host).status_code == 404


def test_one_table_by_name(storage, mcle):
    storage.table.create(RG, ACCOUNT, "named")
    host = {"Host": f"{ACCOUNT}.table.core.windows.net", "Accept": "application/json;odata=nometadata"}
    assert requests.get(f"{mcle}/Tables('named')", headers=host).json() == {"TableName": "named"}


# verifies(L2): azure/eventgrid: SystemTopicEventSubscriptions_CreateOrUpdate
# verifies(L2): azure/appconfiguration: ConfigurationStores_Create
def test_unset_properties_stay_unset(mcle):
    """What a client does not set is not filled in, or Terraform plans to remove it."""
    ResourceManagementClient(_Unused(), SUB, **arm(mcle)).resource_groups.create_or_update(RG, {"location": "eastus"})
    stores = AppConfigurationManagementClient(_Unused(), SUB, **arm(mcle)).configuration_stores
    store = stores.begin_create(RG, "unsetstore1", {
        "location": "eastus", "sku": {"name": "standard"},
        "properties": {"encryption": {"keyVaultProperties": {}}}}).result().as_dict()
    assert "public_network_access" not in store and "encryption" not in store
    assert "publicNetworkAccess" not in store.get("properties", {}) and "encryption" not in store.get("properties", {})
