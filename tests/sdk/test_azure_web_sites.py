# verifies(L2): azure/web: WebApps_CreateOrUpdate, WebApps_Get, WebApps_Update, WebApps_Delete, WebApps_List, WebApps_ListByResourceGroup
# verifies(L2): azure/web: CheckNameAvailability, WebApps_Start, WebApps_Stop, WebApps_Restart, WebApps_ListPublishingCredentials
import inspect
import uuid

import pytest
from azure.core.exceptions import ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.web import WebSiteManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _UnusedCredential:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def web(mcle):
    return WebSiteManagementClient(_UnusedCredential(), SUB, base_url=mcle, authentication_policy=_Bearer())


def check_name(web, name):
    if "request" in inspect.signature(web.check_name_availability).parameters:
        return web.check_name_availability({"name": name, "type": "Microsoft.Web/sites"})
    return web.check_name_availability(name, "Microsoft.Web/sites")


def uniq(prefix="app"):
    return f"{prefix}{uuid.uuid4().hex[:8]}"


def test_site_lifecycle(web):
    rg = uniq("rg")
    name = uniq()
    site = web.web_apps.begin_create_or_update(
        rg, name, {"location": "eastus", "kind": "app,linux", "tags": {"env": "dev"},
                   "properties": {"httpsOnly": True, "siteConfig": {"linuxFxVersion": "PYTHON|3.12", "alwaysOn": True}}},
    ).result()
    assert site.name == name and site.location == "eastus" and site.type == "Microsoft.Web/sites"
    assert site.default_host_name == f"{name}.azurewebsites.net"
    assert site.state == "Running" and site.https_only is True and site.reserved is True
    assert site.site_config.linux_fx_version == "PYTHON|3.12" and site.site_config.always_on is True

    got = web.web_apps.get(rg, name)
    assert got.id == site.id and got.tags == {"env": "dev"}

    upd = web.web_apps.update(rg, name, {"properties": {"httpsOnly": False}})
    assert upd.https_only is False and upd.tags == {"env": "dev"}
    assert web.web_apps.get(rg, name).site_config.linux_fx_version == "PYTHON|3.12"

    again = web.web_apps.begin_create_or_update(
        rg, name, {"location": "eastus", "kind": "app,linux", "tags": {"env": "prod"}}).result()
    assert again.id == site.id and again.tags == {"env": "prod"}

    web.web_apps.delete(rg, name)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get(rg, name)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update(rg, name, {"tags": {"a": "b"}})


def test_listing_scopes(web):
    rg1, rg2 = uniq("rg"), uniq("rg")
    a, b, c = uniq("a"), uniq("b"), uniq("c")
    for rg, n in ((rg1, a), (rg1, b), (rg2, c)):
        web.web_apps.begin_create_or_update(rg, n, {"location": "eastus"}).result()
    assert sorted(s.name for s in web.web_apps.list_by_resource_group(rg1)) == sorted([a, b])
    assert [s.name for s in web.web_apps.list_by_resource_group(rg2)] == [c]
    assert {a, b, c} <= {s.name for s in web.web_apps.list()}
    assert list(web.web_apps.list_by_resource_group(uniq("empty"))) == []


def test_check_name_availability(web):
    name = uniq("avail")
    assert check_name(web, name).name_available is True
    web.web_apps.begin_create_or_update(uniq("rg"), name, {"location": "eastus"}).result()
    out = check_name(web, name)
    assert out.name_available is False and out.reason == "AlreadyExists"
    assert check_name(web, name.upper()).name_available is False


def test_start_stop_restart(web):
    rg, name = uniq("rg"), uniq()
    web.web_apps.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    web.web_apps.stop(rg, name)
    assert web.web_apps.get(rg, name).state == "Stopped"
    web.web_apps.start(rg, name)
    assert web.web_apps.get(rg, name).state == "Running"
    web.web_apps.stop(rg, name)
    web.web_apps.restart(rg, name)
    assert web.web_apps.get(rg, name).state == "Running"
    for call in (web.web_apps.start, web.web_apps.stop, web.web_apps.restart):
        with pytest.raises(ResourceNotFoundError):
            call(rg, uniq("missing"))


def test_publishing_credentials(web):
    rg, name = uniq("rg"), uniq()
    web.web_apps.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    creds = web.web_apps.begin_list_publishing_credentials(rg, name).result()
    assert creds.publishing_user_name == f"${name}" and creds.publishing_password
    assert creds.scm_uri == f"https://${name}:{creds.publishing_password}@{name}.scm.azurewebsites.net"
    again = web.web_apps.begin_list_publishing_credentials(rg, name).result()
    assert again.publishing_password == creds.publishing_password
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.begin_list_publishing_credentials(rg, uniq("missing")).result()
