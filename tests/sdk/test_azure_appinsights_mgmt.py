# verifies(L2): azure/appinsights: Components_CreateOrUpdate, Components_Get, Components_UpdateTags, Components_Delete, Components_List, Components_ListByResourceGroup
# verifies(L2): azure/appinsights: ComponentCurrentBillingFeatures_Get, ComponentCurrentBillingFeatures_Update, ComponentQuotaStatus_Get
# verifies(L2): azure/appinsights: Workbooks_CreateOrUpdate, Workbooks_Get, Workbooks_Update, Workbooks_Delete, Workbooks_ListByResourceGroup
import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.applicationinsights import ApplicationInsightsManagementClient
from azure.mgmt.applicationinsights.models import (
    ApplicationInsightsComponent,
    ApplicationInsightsComponentBillingFeatures,
    ApplicationInsightsComponentDataVolumeCap,
    TagsResource,
    Workbook,
    WorkbookUpdateParameters,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-ai"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def ai(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    return ApplicationInsightsManagementClient(_UnusedCredential(), SUB, **kw)


def test_components(ai):
    c = ai.components.create_or_update(RG, "app1", ApplicationInsightsComponent(location="eastus", kind="web", application_type="web"))
    assert c.name == "app1" and c.instrumentation_key and c.provisioning_state == "Succeeded"
    assert ai.components.get(RG, "app1").app_id == c.app_id
    assert ai.components.update_tags(RG, "app1", TagsResource(tags={"env": "t"})).tags == {"env": "t"}
    assert "app1" in [x.name for x in ai.components.list_by_resource_group(RG)]
    assert "app1" in [x.name for x in ai.components.list()]

    feats = ai.component_current_billing_features.get(RG, "app1")
    assert feats.current_billing_features
    ai.component_current_billing_features.update(
        RG, "app1", ApplicationInsightsComponentBillingFeatures(data_volume_cap=ApplicationInsightsComponentDataVolumeCap(cap=5))
    )
    assert ai.component_current_billing_features.get(RG, "app1").data_volume_cap.cap == 5
    assert ai.component_quota_status.get(RG, "app1").app_id == c.app_id

    ai.components.delete(RG, "app1")
    with pytest.raises(ResourceNotFoundError):
        ai.components.get(RG, "app1")


def test_workbooks(ai):
    rid = "11111111-1111-1111-1111-111111111111"
    wb = ai.workbooks.create_or_update(
        RG, rid, Workbook(location="eastus", display_name="wb", kind="shared", serialized_data="{}", category="workbook")
    )
    assert wb.display_name == "wb"
    assert ai.workbooks.get(RG, rid).category == "workbook"
    other = "22222222-2222-2222-2222-222222222222"
    ai.workbooks.create_or_update(RG, other, Workbook(location="eastus", display_name="t", kind="shared", serialized_data="{}", category="TSG"))
    assert rid in [w.name for w in ai.workbooks.list_by_resource_group(RG, category="workbook")]
    assert other not in [w.name for w in ai.workbooks.list_by_resource_group(RG, category="workbook")]
    assert other in [w.name for w in ai.workbooks.list_by_resource_group(RG, category="TSG")]
    renamed = ai.workbooks.update(RG, rid, workbook_update_parameters=WorkbookUpdateParameters(display_name="renamed"))
    assert renamed.display_name == "renamed"
    ai.workbooks.delete(RG, rid)
    with pytest.raises(ResourceNotFoundError):
        ai.workbooks.get(RG, rid)
