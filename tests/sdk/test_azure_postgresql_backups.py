# verifies(L2): azure/postgresql: BackupsAutomaticAndOnDemand_Create, BackupsAutomaticAndOnDemand_Get, BackupsAutomaticAndOnDemand_Delete, BackupsAutomaticAndOnDemand_ListByServer, VirtualEndpoints_Create, VirtualEndpoints_Get, VirtualEndpoints_Update, VirtualEndpoints_Delete, VirtualEndpoints_ListByServer
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def test_on_demand_backups_and_virtual_endpoints(mcle):
    try:
        from azure.mgmt.postgresqlflexibleservers import PostgreSQLManagementClient
    except ImportError:
        from azure.mgmt.rdbms.postgresql_flexibleservers import PostgreSQLManagementClient
    pg = PostgreSQLManagementClient(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer())
    if not hasattr(pg, "backups_automatic_and_on_demand"):
        pytest.skip("this SDK has no on-demand backups")
    rg, server = f"rg{uuid.uuid4().hex[:8]}", f"pg{uuid.uuid4().hex[:12]}"
    pg.servers.begin_create_or_update(rg, server, {
        "location": "eastus", "properties": {"administratorLogin": "admin1",
                                             "administratorLoginPassword": "Passw0rd!x"}}).result()
    backups = pg.backups_automatic_and_on_demand
    backups.begin_create(rg, server, "before").result()
    assert backups.get(rg, server, "before").name == "before"
    assert [b.name for b in backups.list_by_server(rg, server)] == ["before"]
    backups.begin_delete(rg, server, "before").result()
    with pytest.raises(ResourceNotFoundError):
        backups.get(rg, server, "before")

    endpoints = pg.virtual_endpoints
    endpoints.begin_create(rg, server, "ve", {"properties": {"endpointType": "ReadWrite", "members": [server]}}).result()
    endpoints.begin_update(rg, server, "ve", {"properties": {"members": [server, "other"]}}).result()
    assert endpoints.get(rg, server, "ve").members == [server, "other"]
    assert [e.name for e in endpoints.list_by_server(rg, server)] == ["ve"]
    endpoints.begin_delete(rg, server, "ve").result()
    with pytest.raises(ResourceNotFoundError):
        endpoints.get(rg, server, "ve")
