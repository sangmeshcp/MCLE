# verifies(L2): azure/containerapps: ManagedEnvironments_CreateOrUpdate, ManagedEnvironments_Get, ManagedEnvironments_Update, ManagedEnvironments_Delete
# verifies(L2): azure/containerapps: ManagedEnvironments_ListBySubscription, ManagedEnvironments_ListByResourceGroup
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.appcontainers import ContainerAppsAPIClient
from azure.mgmt.appcontainers.models import (
    AppLogsConfiguration,
    ManagedEnvironment,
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
def ca(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-ca", "rg-ca2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    return ContainerAppsAPIClient(_UnusedCredential(), SUB, **kw)


def _env(**kw):
    return ManagedEnvironment(location="eastus", **kw)


def test_environment_lifecycle(ca):
    e = ca.managed_environments.begin_create_or_update(
        "rg-ca", "lc-env1", ManagedEnvironment(
            location="eastus", tags={"a": "1"},
            app_logs_configuration=AppLogsConfiguration(destination="azure-monitor"))).result()
    assert e.name == "lc-env1" and e.location == "eastus"
    assert e.provisioning_state == "Succeeded"
    assert e.default_domain.endswith(".eastus.azurecontainerapps.io")
    assert e.static_ip and e.type == "Microsoft.App/managedEnvironments"
    assert e.id.endswith("/resourceGroups/rg-ca/providers/Microsoft.App/managedEnvironments/lc-env1")

    got = ca.managed_environments.get("rg-ca", "lc-env1")
    assert got.default_domain == e.default_domain and got.tags == {"a": "1"}

    upd = ca.managed_environments.begin_update(
        "rg-ca", "lc-env1", ManagedEnvironment(location="eastus", tags={"a": "2", "b": "3"})).result()
    assert upd.tags == {"a": "2", "b": "3"}
    assert ca.managed_environments.get("rg-ca", "lc-env1").default_domain == e.default_domain

    ca.managed_environments.begin_create_or_update("rg-ca2", "lc-env2", _env()).result()
    assert "lc-env1" in [x.name for x in ca.managed_environments.list_by_resource_group("rg-ca")]
    assert "lc-env2" not in [x.name for x in ca.managed_environments.list_by_resource_group("rg-ca")]
    assert {"lc-env1", "lc-env2"} <= {x.name for x in ca.managed_environments.list_by_subscription()}

    ca.managed_environments.begin_delete("rg-ca", "lc-env1").result()
    with pytest.raises(ResourceNotFoundError):
        ca.managed_environments.get("rg-ca", "lc-env1")
    names = [x.name for x in ca.managed_environments.list_by_subscription()]
    assert "lc-env1" not in names and "lc-env2" in names
    ca.managed_environments.begin_delete("rg-ca2", "lc-env2").result()


def test_environment_missing_and_validation(ca):
    with pytest.raises(ResourceNotFoundError):
        ca.managed_environments.get("rg-ca", "nope")
    with pytest.raises(ResourceNotFoundError):
        ca.managed_environments.begin_update("rg-ca", "nope", _env(tags={"a": "1"})).result()
    ca.managed_environments.begin_delete("rg-ca", "nope").result()
    assert "nope" not in [x.name for x in ca.managed_environments.list_by_resource_group("rg-ca")]
    with pytest.raises(HttpResponseError) as bad:
        ca.managed_environments.begin_create_or_update("rg-ca", "Bad_Name", _env()).result()
    assert bad.value.status_code == 400
    with pytest.raises(HttpResponseError) as noloc:
        ca.managed_environments.begin_create_or_update("rg-ca", "val-env3", ManagedEnvironment(location="")).result()
    assert noloc.value.status_code == 400
