# verifies(L2): azure/cognitiveservices: Deployments_CreateOrUpdate, Deployments_Get, Deployments_Update, Deployments_Delete, Deployments_List
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.cognitiveservices import CognitiveServicesManagementClient
from azure.mgmt.cognitiveservices.models import (
    Account,
    AccountProperties,
    Deployment,
    DeploymentModel,
    DeploymentProperties,
    Sku,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def cs(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    rm.resource_groups.create_or_update("rg-dep", {"location": "eastus"})
    client = CognitiveServicesManagementClient(_UnusedCredential(), SUB, **kw)
    client.accounts.begin_create(
        "rg-dep", "oai", Account(location="eastus", kind="OpenAI", sku=Sku(name="S0"), properties=AccountProperties())
    ).result()
    return client


def _deployment(model="gpt-4o", capacity=10):
    return Deployment(
        sku=Sku(name="Standard", capacity=capacity),
        properties=DeploymentProperties(model=DeploymentModel(format="OpenAI", name=model, version="2024-05-13")),
    )


def test_deployment_lifecycle(cs):
    d = cs.deployments.begin_create_or_update("rg-dep", "oai", "chat", _deployment()).result()
    assert d.name == "chat" and d.properties.provisioning_state == "Succeeded"
    assert d.properties.model.name == "gpt-4o" and d.sku.capacity == 10
    assert d.id.endswith("/accounts/oai/deployments/chat")

    got = cs.deployments.get("rg-dep", "oai", "chat")
    assert got.properties.model.version == "2024-05-13" and got.sku.name == "Standard"

    upd = cs.deployments.begin_update("rg-dep", "oai", "chat", {"sku": {"name": "Standard", "capacity": 25}}).result()
    assert upd.sku.capacity == 25
    again = cs.deployments.get("rg-dep", "oai", "chat")
    assert again.sku.capacity == 25 and again.properties.model.name == "gpt-4o"

    cs.deployments.begin_create_or_update("rg-dep", "oai", "embed", _deployment("text-embedding-3-small", 5)).result()
    assert sorted(x.name for x in cs.deployments.list("rg-dep", "oai")) == ["chat", "embed"]

    cs.deployments.begin_delete("rg-dep", "oai", "embed").result()
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.get("rg-dep", "oai", "embed")
    assert [x.name for x in cs.deployments.list("rg-dep", "oai")] == ["chat"]


def test_deployment_errors(cs):
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.get("rg-dep", "oai", "missing")
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.begin_update("rg-dep", "oai", "missing", {"sku": {"name": "Standard"}}).result()
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.begin_create_or_update("rg-dep", "no-such-account", "chat", _deployment()).result()
    with pytest.raises(ResourceNotFoundError):
        list(cs.deployments.list("rg-dep", "no-such-account"))
    with pytest.raises(HttpResponseError):
        cs.deployments.begin_create_or_update("rg-dep", "oai", "bad", Deployment()).result()
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.begin_delete("rg-dep", "oai", "missing").result()


def test_deployments_removed_with_account(cs):
    cs.deployments.begin_create_or_update("rg-dep", "oai", "tmp", _deployment()).result()
    cs.accounts.begin_delete("rg-dep", "oai").result()
    with pytest.raises(ResourceNotFoundError):
        cs.deployments.get("rg-dep", "oai", "tmp")


def test_deployment_named_like_collection(cs):
    d = cs.deployments.begin_create_or_update("rg-dep", "oai", "deployments-blue", _deployment()).result()
    assert d.name == "deployments-blue"
    assert cs.deployments.get("rg-dep", "oai", "deployments-blue").sku.capacity == 10
    cs.deployments.begin_delete("rg-dep", "oai", "deployments-blue").result()
