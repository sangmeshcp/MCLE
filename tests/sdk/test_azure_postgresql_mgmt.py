# verifies(L2): azure/postgresql: Servers_CreateOrUpdate, Servers_Get, Servers_Update, Servers_Delete, Servers_ListBySubscription, Servers_ListByResourceGroup
# verifies(L2): azure/postgresql: Servers_Start, Servers_Stop, Servers_Restart
# verifies(L2): azure/postgresql: Databases_Create, Databases_Get, Databases_Delete, Databases_ListByServer
# verifies(L2): azure/postgresql: FirewallRules_CreateOrUpdate, FirewallRules_Get, FirewallRules_Delete, FirewallRules_ListByServer
# verifies(L2): azure/postgresql: Configurations_Put, Configurations_Get, Configurations_Update, Configurations_ListByServer
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.rdbms.postgresql_flexibleservers import PostgreSQLManagementClient
from azure.mgmt.rdbms.postgresql_flexibleservers.models import Configuration, Database, FirewallRule, Server, Sku

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-pg"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def pg(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return PostgreSQLManagementClient(_UnusedCredential(), SUB, **kw)


def _server():
    return Server(location="eastus", sku=Sku(name="Standard_B1ms", tier="Burstable"), administrator_login="adm", administrator_login_password="Passw0rd!1", version="16")


def test_server_lifecycle(pg):
    s = pg.servers.begin_create(RG, "srv1", _server()).result()
    assert s.name == "srv1" and s.version == "16"
    assert pg.servers.get(RG, "srv1").administrator_login == "adm"
    assert "srv1" in [x.name for x in pg.servers.list_by_resource_group(RG)]
    assert "srv1" in [x.name for x in pg.servers.list()]
    pg.servers.begin_update(RG, "srv1", {"tags": {"env": "t"}}).result()
    assert pg.servers.get(RG, "srv1").tags == {"env": "t"}
    pg.servers.begin_stop(RG, "srv1").result()
    assert pg.servers.get(RG, "srv1").state == "Stopped"
    pg.servers.begin_start(RG, "srv1").result()
    assert pg.servers.get(RG, "srv1").state == "Ready"
    pg.servers.begin_restart(RG, "srv1").result()
    pg.servers.begin_delete(RG, "srv1").result()
    with pytest.raises(ResourceNotFoundError):
        pg.servers.get(RG, "srv1")


def test_children(pg):
    pg.servers.begin_create(RG, "srv2", _server()).result()
    pg.databases.begin_create(RG, "srv2", "app", Database(charset="UTF8", collation="en_US.utf8")).result()
    assert pg.databases.get(RG, "srv2", "app").charset == "UTF8"
    assert "app" in [d.name for d in pg.databases.list_by_server(RG, "srv2")]
    pg.databases.begin_delete(RG, "srv2", "app").result()
    with pytest.raises(ResourceNotFoundError):
        pg.databases.get(RG, "srv2", "app")

    pg.firewall_rules.begin_create_or_update(RG, "srv2", "office", FirewallRule(start_ip_address="10.0.0.1", end_ip_address="10.0.0.9")).result()
    assert pg.firewall_rules.get(RG, "srv2", "office").end_ip_address == "10.0.0.9"
    assert "office" in [r.name for r in pg.firewall_rules.list_by_server(RG, "srv2")]
    pg.firewall_rules.begin_delete(RG, "srv2", "office").result()
    with pytest.raises(ResourceNotFoundError):
        pg.firewall_rules.get(RG, "srv2", "office")

    pg.configurations.begin_put(RG, "srv2", "max_connections", Configuration(value="200", source="user-override")).result()
    assert pg.configurations.get(RG, "srv2", "max_connections").value == "200"
    pg.configurations.begin_update(RG, "srv2", "max_connections", Configuration(value="300", source="user-override")).result()
    assert pg.configurations.get(RG, "srv2", "max_connections").value == "300"
    assert "max_connections" in [c.name for c in pg.configurations.list_by_server(RG, "srv2")]
