# verifies(L2): azure/sql: Servers_CheckNameAvailability
# verifies(L2): azure/redis: Redis_CheckNameAvailability
# verifies(L2): azure/servicebus: Namespaces_CheckNameAvailability
# verifies(L2): azure/postgresql: NameAvailability_CheckGlobally, NameAvailability_CheckWithLocation
# verifies(L2): azure/apimanagement: ApiManagementService_CheckNameAvailability
"""Name availability answers for the services whose names are DNS labels."""
import uuid

import pytest
from azure.core.exceptions import HttpResponseError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.apimanagement import ApiManagementClient
from azure.mgmt.postgresqlflexibleservers import PostgreSQLManagementClient
from azure.mgmt.redis import RedisManagementClient
from azure.mgmt.resource.resources import ResourceManagementClient
from azure.mgmt.servicebus import ServiceBusManagementClient
from azure.mgmt.sql import SqlManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-names"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def clients(mcle):
    def make(kind):
        return kind(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())

    make(ResourceManagementClient).resource_groups.create_or_update(RG, {"location": "eastus"})
    return make


def unique(prefix):
    return f"{prefix}{uuid.uuid4().hex[:10]}"


def test_sql(clients):
    sql = clients(SqlManagementClient)
    name = unique("sql")

    def check(n):
        return sql.servers.check_name_availability({"name": n, "type": "Microsoft.Sql/servers"})

    assert check(name).available
    sql.servers.begin_create_or_update(RG, name, {
        "location": "eastus", "properties": {"administratorLogin": "a",
                                             "administratorLoginPassword": "Passw0rd!x"}}).result()
    taken = check(name)
    assert not taken.available and taken.reason == "AlreadyExists"
    assert check("-bad").reason == "Invalid" and check("UPPER").reason == "Invalid"


def test_redis(clients):
    redis = clients(RedisManagementClient)
    name = unique("redis")

    def check(n):
        redis.redis.check_name_availability({"name": n, "type": "Microsoft.Cache/redis"})

    check(name)
    redis.redis.begin_create(RG, name, {
        "location": "eastus", "properties": {"sku": {"name": "Basic", "family": "C", "capacity": 0}}}).result()
    for bad in (name, "a--b"):
        with pytest.raises(HttpResponseError):
            check(bad)


def test_servicebus(clients):
    bus = clients(ServiceBusManagementClient)
    name = unique("sb")

    def check(n):
        return bus.namespaces.check_name_availability({"name": n})

    assert check(name).name_available
    bus.namespaces.begin_create_or_update(RG, name, {"location": "eastus"}).result()
    taken = check(name)
    assert not taken.name_available and taken.reason == "NameInUse"
    assert check("abc").reason == "InvalidName"


def test_postgresql(clients):
    pg = clients(PostgreSQLManagementClient)
    name = unique("pg")
    body = {"name": name, "type": "Microsoft.DBforPostgreSQL/flexibleServers"}
    assert pg.name_availability.check_globally(body).name_available
    pg.servers.begin_create_or_update(RG, name, {
        "location": "eastus", "properties": {"administratorLogin": "a",
                                             "administratorLoginPassword": "Passw0rd!x",
                                             "version": "16"}}).result()
    taken = pg.name_availability.check_with_location("eastus", body)
    assert not taken.name_available and taken.reason == "AlreadyExists"
    assert pg.name_availability.check_globally({**body, "name": "A"}).reason == "Invalid"


def test_apim(clients):
    apim = clients(ApiManagementClient)
    name = unique("apim")

    def check(n):
        return apim.api_management_service.check_name_availability({"name": n})

    assert check(name).name_available
    apim.api_management_service.begin_create_or_update(RG, name, {
        "location": "eastus", "sku": {"name": "Developer", "capacity": 1},
        "properties": {"publisherEmail": "a@example.com", "publisherName": "a"}}).result()
    taken = check(name)
    assert not taken.name_available and taken.reason == "AlreadyExists"
    assert check("1abc").reason == "Invalid"
