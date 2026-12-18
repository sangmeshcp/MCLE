# verifies(L2): azure/containerapps: ContainerApps_CreateOrUpdate, ContainerApps_Get, ContainerApps_Update, ContainerApps_Delete
# verifies(L2): azure/containerapps: ContainerApps_ListBySubscription, ContainerApps_ListByResourceGroup
# verifies(L2): azure/containerapps: ContainerApps_ListSecrets, ContainerApps_Start, ContainerApps_Stop
import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.appcontainers import ContainerAppsAPIClient
from azure.mgmt.appcontainers.models import (
    Configuration,
    Container,
    ContainerApp,
    Ingress,
    ManagedEnvironment,
    Secret,
    Template,
)
from azure.mgmt.resource.resources import ResourceManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


def _has_running_status():
    return hasattr(ContainerApp(location="eastus"), "running_status")


@pytest.fixture
def ca(mcle):
    kw = dict(base_url=mcle, authentication_policy=_Bearer())
    rm = ResourceManagementClient(_UnusedCredential(), SUB, **kw)
    for rg in ("rg-ca", "rg-ca2"):
        rm.resource_groups.create_or_update(rg, {"location": "eastus"})
    c = ContainerAppsAPIClient(_UnusedCredential(), SUB, **kw)
    c.managed_environments.begin_create_or_update("rg-ca", "app-env", ManagedEnvironment(location="eastus")).result()
    return c


ENV_ID = f"/subscriptions/{SUB}/resourceGroups/rg-ca/providers/Microsoft.App/managedEnvironments/app-env"


def _app(image="mcr.microsoft.com/k8se/quickstart:latest", secrets=None, **kw):
    return ContainerApp(
        location="eastus", environment_id=ENV_ID,
        configuration=Configuration(
            ingress=Ingress(external=True, target_port=80), secrets=secrets),
        template=Template(containers=[Container(name="main", image=image)]), **kw)


def _status(app):
    return app.running_status if _has_running_status() else None


def test_app_lifecycle(ca):
    a = ca.container_apps.begin_create_or_update("rg-ca", "lc-app1", _app(tags={"a": "1"})).result()
    assert a.name == "lc-app1" and a.provisioning_state == "Succeeded"
    assert a.type == "Microsoft.App/containerApps"
    assert a.managed_environment_id == ENV_ID
    assert a.latest_revision_name.startswith("lc-app1--")
    assert a.configuration.ingress.fqdn.startswith("lc-app1.")
    if _has_running_status():
        assert a.running_status == "Running"

    got = ca.container_apps.get("rg-ca", "lc-app1")
    assert got.latest_revision_name == a.latest_revision_name and got.tags == {"a": "1"}

    upd = ca.container_apps.begin_update("rg-ca", "lc-app1", ContainerApp(
        location="eastus", tags={"a": "2"})).result()
    assert upd.tags == {"a": "2"}
    assert upd.template.containers[0].image == "mcr.microsoft.com/k8se/quickstart:latest"

    ca.container_apps.begin_create_or_update("rg-ca2", "lc-app2", _app()).result()
    in_rg = [x.name for x in ca.container_apps.list_by_resource_group("rg-ca")]
    assert "lc-app1" in in_rg and "lc-app2" not in in_rg
    assert {"lc-app1", "lc-app2"} <= {x.name for x in ca.container_apps.list_by_subscription()}

    ca.container_apps.begin_delete("rg-ca", "lc-app1").result()
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.get("rg-ca", "lc-app1")
    names = [x.name for x in ca.container_apps.list_by_subscription()]
    assert "lc-app1" not in names and "lc-app2" in names
    ca.container_apps.begin_delete("rg-ca2", "lc-app2").result()


def test_app_start_stop(ca):
    ca.container_apps.begin_create_or_update("rg-ca", "ss-app", _app()).result()
    stopped = ca.container_apps.begin_stop("rg-ca", "ss-app").result()
    assert stopped is None or _status(stopped) in (None, "Stopped")
    if _has_running_status():
        assert ca.container_apps.get("rg-ca", "ss-app").running_status == "Stopped"
    started = ca.container_apps.begin_start("rg-ca", "ss-app").result()
    assert started is None or _status(started) in (None, "Running")
    if _has_running_status():
        assert ca.container_apps.get("rg-ca", "ss-app").running_status == "Running"
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.begin_stop("rg-ca", "ss-missing").result()
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.begin_start("rg-ca", "ss-missing").result()


def test_app_secrets(ca):
    ca.container_apps.begin_create_or_update(
        "rg-ca", "sec-app1", _app(secrets=[Secret(name="db", value="hunter2"), Secret(name="k", value="v")])).result()
    ca.container_apps.begin_create_or_update("rg-ca", "sec-app2", _app(secrets=[Secret(name="other", value="x")])).result()
    got = ca.container_apps.get("rg-ca", "sec-app1")
    assert [s.name for s in got.configuration.secrets] == ["db", "k"]
    assert all(s.value is None for s in got.configuration.secrets)
    assert all(s.value is None for a in ca.container_apps.list_by_subscription() for s in (a.configuration.secrets or []))
    secrets = ca.container_apps.list_secrets("rg-ca", "sec-app1").value
    assert {s.name: s.value for s in secrets} == {"db": "hunter2", "k": "v"}
    assert [s.name for s in ca.container_apps.list_secrets("rg-ca", "sec-app2").value] == ["other"]
    ca.container_apps.begin_create_or_update("rg-ca", "sec-app3", _app()).result()
    assert ca.container_apps.list_secrets("rg-ca", "sec-app3").value == []
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.list_secrets("rg-ca", "sec-missing")


def test_app_missing_and_validation(ca):
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.get("rg-ca", "val-nope")
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.begin_update("rg-ca", "val-nope", ContainerApp(location="eastus", tags={"a": "1"})).result()
    ca.container_apps.begin_delete("rg-ca", "val-nope").result()
    tpl = Template(containers=[Container(name="m", image="x")])
    with pytest.raises(HttpResponseError) as bad:
        ca.container_apps.begin_create_or_update("rg-ca", "Bad_Name", _app()).result()
    assert bad.value.status_code == 400
    with pytest.raises(HttpResponseError) as dbl:
        ca.container_apps.begin_create_or_update("rg-ca", "bad--name", _app()).result()
    assert dbl.value.status_code == 400
    with pytest.raises(HttpResponseError) as noenv:
        ca.container_apps.begin_create_or_update("rg-ca", "val-app", ContainerApp(location="eastus", template=tpl)).result()
    assert noenv.value.status_code == 400
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.begin_create_or_update("rg-ca", "val-app", ContainerApp(
            location="eastus", environment_id=ENV_ID.replace("app-env", "ghost"), template=tpl)).result()
    with pytest.raises(HttpResponseError) as notpl:
        ca.container_apps.begin_create_or_update("rg-ca", "val-app", ContainerApp(
            location="eastus", environment_id=ENV_ID)).result()
    assert notpl.value.status_code == 400
    with pytest.raises(HttpResponseError) as noloc:
        ca.container_apps.begin_create_or_update("rg-ca", "val-app", ContainerApp(
            location="", environment_id=ENV_ID, template=tpl)).result()
    assert noloc.value.status_code == 400
    with pytest.raises(ResourceNotFoundError):
        ca.container_apps.get("rg-ca", "val-app")


def test_environment_in_use_cannot_be_deleted(ca):
    ca.managed_environments.begin_create_or_update("rg-ca", "busy-env", ManagedEnvironment(location="eastus")).result()
    env_id = ENV_ID.replace("app-env", "busy-env")
    ca.container_apps.begin_create_or_update("rg-ca", "busy-app", ContainerApp(
        location="eastus", environment_id=env_id,
        template=Template(containers=[Container(name="m", image="x")]))).result()
    with pytest.raises(HttpResponseError) as busy:
        ca.managed_environments.begin_delete("rg-ca", "busy-env").result()
    assert busy.value.status_code == 409
    ca.container_apps.begin_delete("rg-ca", "busy-app").result()
    ca.managed_environments.begin_delete("rg-ca", "busy-env").result()
    with pytest.raises(ResourceNotFoundError):
        ca.managed_environments.get("rg-ca", "busy-env")
