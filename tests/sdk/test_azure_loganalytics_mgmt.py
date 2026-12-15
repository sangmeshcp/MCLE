# verifies(L2): azure/loganalytics: Workspaces_CreateOrUpdate, Workspaces_Get, Workspaces_Update, Workspaces_Delete, Workspaces_List, Workspaces_ListByResourceGroup
# verifies(L2): azure/loganalytics: SharedKeys_GetSharedKeys, SharedKeys_Regenerate, DeletedWorkspaces_List, DeletedWorkspaces_ListByResourceGroup
# verifies(L2): azure/loganalytics: SavedSearches_CreateOrUpdate, SavedSearches_Get, SavedSearches_Delete, SavedSearches_ListByWorkspace
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.loganalytics import LogAnalyticsManagementClient
from azure.mgmt.loganalytics.models import SavedSearch, Tag, Workspace, WorkspaceSku
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-la"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def la(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return LogAnalyticsManagementClient(_UnusedCredential(), SUB, **kw)


def test_workspaces(la):
    ws = la.workspaces.begin_create_or_update(RG, "ws1", Workspace(
        location="eastus", tags={"env": "t"}, retention_in_days=60, sku=WorkspaceSku(name="PerGB2018"))).result()
    assert ws.name == "ws1" and ws.provisioning_state == "Succeeded"
    assert ws.customer_id and ws.retention_in_days == 60
    assert la.workspaces.get(RG, "ws1").customer_id == ws.customer_id
    up = la.workspaces.update(RG, "ws1", {"tags": {"env": "u"}})
    assert up.tags == {"env": "u"} and up.customer_id == ws.customer_id
    assert "ws1" in [w.name for w in la.workspaces.list_by_resource_group(RG)]
    assert "ws1" in [w.name for w in la.workspaces.list()]

    keys = la.shared_keys.get_shared_keys(RG, "ws1")
    assert keys.primary_shared_key and keys.secondary_shared_key
    assert la.shared_keys.get_shared_keys(RG, "ws1").primary_shared_key == keys.primary_shared_key
    assert la.shared_keys.regenerate(RG, "ws1").primary_shared_key != keys.primary_shared_key

    assert list(la.deleted_workspaces.list()) == []
    assert list(la.deleted_workspaces.list_by_resource_group(RG)) == []

    la.workspaces.begin_delete(RG, "ws1").result()
    with pytest.raises(ResourceNotFoundError):
        la.workspaces.get(RG, "ws1")


def test_saved_searches(la):
    la.workspaces.begin_create_or_update(RG, "ws2", Workspace(location="eastus")).result()
    s = la.saved_searches.create_or_update(RG, "ws2", "errors", SavedSearch(
        category="Ops", display_name="Errors", query="Event | where Level == 'Error'", version=2,
        tags=[Tag(name="team", value="sre")]))
    assert s.display_name == "Errors" and s.query.startswith("Event")
    got = la.saved_searches.get(RG, "ws2", "errors")
    assert got.category == "Ops" and got.version == 2
    assert [x.display_name for x in la.saved_searches.list_by_workspace(RG, "ws2").value] == ["Errors"]
    la.saved_searches.delete(RG, "ws2", "errors")
    with pytest.raises(ResourceNotFoundError):
        la.saved_searches.get(RG, "ws2", "errors")
    la.saved_searches.create_or_update(RG, "ws2", "cascade", SavedSearch(
        category="Ops", display_name="Cascade", query="Event", version=2))
    assert la.saved_searches.get(RG, "ws2", "cascade").display_name == "Cascade"
    la.workspaces.begin_delete(RG, "ws2").result()
    with pytest.raises(ResourceNotFoundError):
        la.saved_searches.get(RG, "ws2", "cascade")
