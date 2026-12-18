# verifies(L2): azure/apimanagement: NamedValue_CreateOrUpdate, NamedValue_Get, NamedValue_Update, NamedValue_Delete, NamedValue_ListByService
# verifies(L2): azure/apimanagement: Policy_Get, Policy_GetEntityTag, Policy_CreateOrUpdate, Policy_Delete
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.apimanagement import ApiManagementClient
from azure.mgmt.apimanagement.models import (
    ApiManagementServiceResource,
    ApiManagementServiceSkuProperties,
    NamedValueCreateContract,
    NamedValueUpdateParameters,
    PolicyContract,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"
RG = "rg-apim-nv"
SVC = "svc-nv"

XML = "<policies><inbound><base /></inbound><backend><base /></backend><outbound><base /></outbound><on-error><base /></on-error></policies>"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def apim(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    ResourceManagementClient(_UnusedCredential(), SUB, **kw).resource_groups.create_or_update(RG, {"location": "eastus"})
    c = ApiManagementClient(_UnusedCredential(), SUB, **kw)
    c.api_management_service.begin_create_or_update(RG, SVC, ApiManagementServiceResource(
        location="eastus", publisher_email="admin@example.com", publisher_name="Example",
        sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1))).result()
    return c


def test_named_value_lifecycle(apim):
    nv = apim.named_value
    a = nv.begin_create_or_update(RG, SVC, "nv-a", NamedValueCreateContract(
        display_name="nv-a", value="hello", tags=["t1"])).result()
    assert a.name == "nv-a" and a.display_name == "nv-a" and a.value == "hello" and a.secret is False
    assert a.tags == ["t1"] and a.type.endswith("namedValues")

    s = nv.begin_create_or_update(RG, SVC, "nv-secret", NamedValueCreateContract(
        display_name="nv-secret", value="s3cret", secret=True)).result()
    assert s.secret is True and s.value is None
    assert nv.get(RG, SVC, "nv-secret").value is None

    got = nv.get(RG, SVC, "nv-a")
    assert got.value == "hello" and got.id == a.id

    up = nv.begin_update(RG, SVC, "nv-a", "*", NamedValueUpdateParameters(value="changed", tags=["t2", "t3"])).result()
    assert up.value == "changed" and up.tags == ["t2", "t3"] and up.display_name == "nv-a"
    assert nv.get(RG, SVC, "nv-a").value == "changed"

    for i in range(3):
        nv.begin_create_or_update(RG, SVC, f"nv-p{i}", NamedValueCreateContract(
            display_name=f"nv-p{i}", value=str(i))).result()
    names = sorted(x.name for x in nv.list_by_service(RG, SVC))
    assert names == ["nv-a", "nv-p0", "nv-p1", "nv-p2", "nv-secret"]
    assert len(list(nv.list_by_service(RG, SVC, top=2))) >= 2

    nv.delete(RG, SVC, "nv-p0", "*")
    with pytest.raises(ResourceNotFoundError):
        nv.get(RG, SVC, "nv-p0")
    with pytest.raises(ResourceNotFoundError):
        nv.delete(RG, SVC, "nv-p0", "*")
    assert "nv-p0" not in [x.name for x in nv.list_by_service(RG, SVC)]


def test_named_value_errors(apim):
    nv = apim.named_value
    with pytest.raises(ResourceNotFoundError):
        nv.get(RG, SVC, "missing")
    with pytest.raises(ResourceNotFoundError):
        nv.begin_update(RG, SVC, "missing", "*", NamedValueUpdateParameters(value="x")).result()
    with pytest.raises(ResourceNotFoundError):
        nv.get(RG, "no-such-service", "nv-a")
    with pytest.raises(ResourceNotFoundError):
        nv.begin_create_or_update(RG, "no-such-service", "nv-z", NamedValueCreateContract(
            display_name="nv-z", value="v")).result()
    with pytest.raises(ResourceNotFoundError):
        list(nv.list_by_service(RG, "no-such-service"))
    with pytest.raises(HttpResponseError) as e:
        nv.begin_create_or_update(RG, SVC, "nv-nodisplay", NamedValueCreateContract(display_name="", value="v")).result()
    assert e.value.status_code == 400


def test_policy_lifecycle(apim):
    pol = apim.policy
    default = pol.get(RG, SVC, "policy")
    assert default.value and "<policies>" in default.value
    assert pol.get_entity_tag(RG, SVC, "policy") is True

    created = pol.create_or_update(RG, SVC, "policy", PolicyContract(value=XML, format="xml"))
    assert created.name == "policy" and "<on-error>" in created.value
    assert pol.get(RG, SVC, "policy").value == created.value
    assert pol.get_entity_tag(RG, SVC, "policy") is True

    again = pol.create_or_update(RG, SVC, "policy", PolicyContract(
        value=XML.replace("<on-error><base /></on-error>", ""), format="xml"))
    assert "<on-error>" not in again.value

    pol.delete(RG, SVC, "policy", "*")
    assert "<on-error>" not in pol.get(RG, SVC, "policy").value

    with pytest.raises(ResourceNotFoundError):
        pol.get(RG, "no-such-service", "policy")
    with pytest.raises(ResourceNotFoundError):
        pol.create_or_update(RG, "no-such-service", "policy", PolicyContract(value=XML))
    with pytest.raises(ResourceNotFoundError):
        pol.delete(RG, "no-such-service", "policy", "*")
    with pytest.raises(HttpResponseError) as e:
        pol.create_or_update(RG, SVC, "policy", PolicyContract(value=""))
    assert e.value.status_code == 400
    with pytest.raises(HttpResponseError) as e:
        pol.create_or_update(RG, SVC, "policy", PolicyContract(value=XML), if_match='"stale"')
    assert e.value.status_code == 412


def test_named_value_on_service_named_like_collection(apim):
    c = apim.api_management_service
    c.begin_create_or_update(RG, "namedvalues-dev", ApiManagementServiceResource(
        location="eastus", publisher_email="admin@example.com", publisher_name="Example",
        sku=ApiManagementServiceSkuProperties(name="Developer", capacity=1))).result()
    n = apim.named_value.begin_create_or_update(RG, "namedvalues-dev", "nv-x", NamedValueCreateContract(
        display_name="nv-x", value="1")).result()
    assert n.name == "nv-x"
    assert apim.named_value.get(RG, "namedvalues-dev", "nv-x").value == "1"


def test_policy_delete_honours_if_match(apim):
    apim.policy.create_or_update(RG, SVC, "policy", PolicyContract(value=XML, format="xml"))
    with pytest.raises(HttpResponseError) as e:
        apim.policy.delete(RG, SVC, "policy", '"stale"')
    assert e.value.status_code == 412
    assert "<on-error>" in apim.policy.get(RG, SVC, "policy").value
