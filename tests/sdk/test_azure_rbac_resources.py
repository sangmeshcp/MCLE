# verifies(L2): azure/authorization: RoleAssignments_Create
"""A role assigned at one resource allows it and its children, denies its sibling, and a role
assigned at the resource group or subscription allows both."""
import uuid

import pytest
import requests
from azure.core.exceptions import HttpResponseError

from conftest import start
from test_azure_rbac import ARM, SUB, clients, oid

RG = f"/subscriptions/{SUB}/resourceGroups/scoped"
ROLES = {"Reader": "acdd72a7-3385-48ef-bd42-f606fba81ae7",
         "Key Vault Secrets User": "4633458b-17de-408a-b874-0445c86b69e6",
         "Contributor": "b24988ac-6180-42a0-ab88-20f7382dd24c"}


@pytest.fixture(scope="module")
def https(tmp_path_factory):
    for url in start():
        import urllib.request
        bundle = tmp_path_factory.mktemp("ca") / "ca.pem"
        bundle.write_bytes(urllib.request.urlopen(f"{url}/_mcle/ca.pem").read())
        yield url, url.replace("http://", "https://"), str(bundle)


class Enforced:
    def __init__(self, url):
        self.url = url

    def __enter__(self):
        requests.post(f"{self.url}/_mcle/iam/mode", json={"mode": "enforce"}).raise_for_status()

    def __exit__(self, *exc):
        requests.post(f"{self.url}/_mcle/iam/mode", json={"mode": "audit"}).raise_for_status()


def queue_reader(https, monkeypatch):
    _, admin, _ = clients(https[1], monkeypatch, https[2], "admin-app")
    ROLES["queue-reader"] = str(uuid.UUID(int=7))
    admin.role_definitions.create_or_update(f"/subscriptions/{SUB}", ROLES["queue-reader"], {
        "role_name": "queue-reader", "assignable_scopes": [f"/subscriptions/{SUB}"],
        "permissions": [{"data_actions": ["Microsoft.Storage/storageAccounts/queueServices/queues/messages/read"]}]})


def principal(https, monkeypatch, scope, role="Reader"):
    http, url, bundle = https
    _, admin, resources = clients(url, monkeypatch, bundle, "admin-app")
    resources.resource_groups.create_or_update("scoped", {"location": "eastus"})
    cred, _, mine = clients(url, monkeypatch, bundle, f"app-{uuid.uuid4().hex}")
    admin.role_assignments.create(scope, str(uuid.uuid4()), {
        "role_definition_id": f"/subscriptions/{SUB}/providers/Microsoft.Authorization/roleDefinitions/{ROLES[role]}",
        "principal_id": oid(cred)})
    return cred, mine


def may_read(mine, resource):
    try:
        mine.resources.get_by_id(resource, api_version="2023-01-01")
    except HttpResponseError as e:
        return e.status_code != 403
    return True


# The resource's path under the resource group, with {} for the name that differs between siblings,
# and the path of a parent resource if it has one.
TYPES = [
    "Microsoft.KeyVault/vaults/{}",
    "Microsoft.Storage/storageAccounts/{}",
    "Microsoft.Storage/storageAccounts/acct/blobServices/default/containers/{}",
    "Microsoft.ServiceBus/namespaces/{}",
    "Microsoft.ServiceBus/namespaces/ns/queues/{}",
    "Microsoft.ServiceBus/namespaces/ns/topics/{}",
    "Microsoft.EventHub/namespaces/{}",
    "Microsoft.EventHub/namespaces/ns/eventhubs/{}",
    "Microsoft.DocumentDB/databaseAccounts/{}",
    "Microsoft.DocumentDB/databaseAccounts/acct/sqlDatabases/{}",
    "Microsoft.Sql/servers/{}",
    "Microsoft.Sql/servers/server/databases/{}",
    "Microsoft.Web/sites/{}",
    "Microsoft.Web/serverfarms/{}",
    "Microsoft.Compute/virtualMachines/{}",
    "Microsoft.Compute/disks/{}",
    "Microsoft.ContainerService/managedClusters/{}",
    "Microsoft.App/containerApps/{}",
    "Microsoft.Cache/redis/{}",
    "Microsoft.DBforPostgreSQL/flexibleServers/{}",
    "Microsoft.Network/loadBalancers/{}",
    "Microsoft.Network/virtualNetworks/{}",
    "Microsoft.Network/dnsZones/{}",
    "Microsoft.Network/privateDnsZones/{}",
    "Microsoft.EventGrid/topics/{}",
    "Microsoft.OperationalInsights/workspaces/{}",
    "Microsoft.Insights/components/{}",
    "Microsoft.ManagedIdentity/userAssignedIdentities/{}",
    "Microsoft.ApiManagement/service/{}",
    "Microsoft.AppConfiguration/configurationStores/{}",
    "Microsoft.CognitiveServices/accounts/{}",
    "Microsoft.Communication/communicationServices/{}",
    "Microsoft.Communication/emailServices/{}",
    "Microsoft.Communication/emailServices/mail/domains/{}",
    "Microsoft.Resources/deployments/{}",
]


@pytest.mark.parametrize("path", TYPES, ids=[t.replace("/", ".").replace("{}", "x") for t in TYPES])
def test_assignment_at_resource_scope(https, monkeypatch, path):
    a, b = (f"{RG}/providers/{path.format(n)}" for n in ("alpha", "bravo"))
    _, on_a = principal(https, monkeypatch, a)
    _, on_group = principal(https, monkeypatch, RG)
    _, on_subscription = principal(https, monkeypatch, f"/subscriptions/{SUB}")
    with Enforced(https[0]):
        assert may_read(on_a, a), "denied on the assigned resource"
        assert not may_read(on_a, b), "allowed on a sibling"
        assert may_read(on_group, a) and may_read(on_group, b)
        assert may_read(on_subscription, b)


def status(https, cred, host, path):
    token = cred.get_token(ARM).token
    return requests.get(f"{https[0]}{path}", headers={"Host": host, "Authorization": f"Bearer {token}",
                                                      "x-ms-version": "2023-11-03"}).status_code


def test_data_actions_follow_the_assignment_scope(https, monkeypatch):
    http, url, bundle = https
    _, _, resources = clients(url, monkeypatch, bundle, "admin-app")
    resources.resource_groups.create_or_update("scoped", {"location": "eastus"})
    vaults = [f"{RG}/providers/Microsoft.KeyVault/vaults/{n}" for n in ("vaulta", "vaultb")]
    accounts = [f"{RG}/providers/Microsoft.Storage/storageAccounts/{n}" for n in ("storea", "storeb")]
    for n in ("vaulta", "vaultb"):
        resources.resources.begin_create_or_update(
            "scoped", "Microsoft.KeyVault", "", "vaults", n, api_version="2023-07-01", parameters={
                "location": "eastus", "properties": {"tenantId": str(uuid.UUID(int=1)), "accessPolicies": [],
                                                     "sku": {"family": "A", "name": "standard"}}}).result()
    for n in ("storea", "storeb"):
        resources.resources.begin_create_or_update(
            "scoped", "Microsoft.Storage", "", "storageAccounts", n, api_version="2023-01-01",
            parameters={"location": "eastus", "kind": "StorageV2", "sku": {"name": "Standard_LRS"}}).result()
    secret, _ = principal(https, monkeypatch, f"{vaults[0]}/secrets/s1", "Key Vault Secrets User")
    vault, _ = principal(https, monkeypatch, vaults[0], "Key Vault Secrets User")
    queue_reader(https, monkeypatch)
    queue, _ = principal(https, monkeypatch, f"{accounts[0]}/queueServices/default/queues/q1", "queue-reader")
    with Enforced(http):
        get = lambda cred, v, s: status(https, cred, f"{v}.vault.azure.net", f"/secrets/{s}?api-version=7.4")
        assert get(secret, "vaulta", "s1") != 403
        assert get(secret, "vaulta", "s2") == 403
        assert get(secret, "vaultb", "s1") == 403
        assert get(vault, "vaulta", "s2") != 403
        assert get(vault, "vaultb", "s2") == 403
        peek = lambda a, q: status(https, queue, f"{a}.queue.core.windows.net", f"/{q}/messages?peekonly=true")
        assert peek("storea", "q1") != 403
        assert peek("storea", "q2") == 403
        assert peek("storeb", "q1") == 403


def test_a_topic_name_in_two_regions_needs_a_grant_covering_both(https, monkeypatch):
    """Event Grid topic names are unique only per region, and MCLE's data plane takes the name."""
    http, url, bundle = https
    _, _, resources = clients(url, monkeypatch, bundle, "admin-app")
    groups = {"scoped": "eastus", "scoped-too": "westus"}
    for group, region in groups.items():
        resources.resource_groups.create_or_update(group, {"location": region})
        resources.resources.begin_create_or_update(
            group, "Microsoft.EventGrid", "", "topics", "twin", api_version="2022-06-15",
            parameters={"location": region}).result()
    _, admin, _ = clients(url, monkeypatch, bundle, "admin-app")
    ROLES["topic-sender"] = str(uuid.UUID(int=8))
    admin.role_definitions.create_or_update(f"/subscriptions/{SUB}", ROLES["topic-sender"], {
        "role_name": "topic-sender", "assignable_scopes": [f"/subscriptions/{SUB}"],
        "permissions": [{"data_actions": ["Microsoft.EventGrid/topics/events/send/action"]}]})
    on_one = [principal(https, monkeypatch,
                        f"/subscriptions/{SUB}/resourceGroups/{g}/providers/Microsoft.EventGrid/topics/twin",
                        "topic-sender")[0] for g in groups]
    on_both, _ = principal(https, monkeypatch, f"/subscriptions/{SUB}", "topic-sender")

    def send(cred):
        return requests.post(f"{url}/api/events", verify=bundle, json=[], headers={
            "Host": "twin.eastus-1.eventgrid.azure.net",
            "Authorization": f"Bearer {cred.get_token(ARM).token}"}).status_code
    with Enforced(http):
        for cred in on_one:
            assert send(cred) == 403
        assert send(on_both) != 403



def test_email_is_sent_on_a_communication_service(https, monkeypatch):
    http, url, bundle = https
    _, _, resources = clients(url, monkeypatch, bundle, "admin-app")
    resources.resource_groups.create_or_update("scoped", {"location": "eastus"})
    base = f"{RG}/providers/Microsoft.Communication/communicationServices"
    for name in ("mailer-a", "mailer-b"):
        resources.resources.begin_create_or_update(
            "scoped", "Microsoft.Communication", "", "communicationServices", name, api_version="2023-04-01",
            parameters={"location": "global", "properties": {"dataLocation": "Europe"}}).result()
    cred, _ = principal(https, monkeypatch, f"{base}/mailer-a", "Contributor")
    with Enforced(http):
        def send(name):
            return requests.post(
                f"{url}/emails:send?api-version=2025-09-01", verify=bundle,
                headers={"Host": f"{name}.communication.azure.com",
                         "Authorization": f"Bearer {cred.get_token(ARM).token}"},
                json={"senderAddress": "a@x.example", "content": {"subject": "s", "plainText": "b"},
                      "recipients": {"to": [{"address": "b@x.example"}]}}).status_code
        assert send("mailer-a") != 403, "denied on the assigned resource"
        assert send("mailer-b") == 403, "allowed on a sibling"
