# verifies(L2): azure/web: WebApps_GetConfiguration, WebApps_CreateOrUpdateConfiguration, WebApps_UpdateConfiguration
# verifies(L2): azure/web: WebApps_ListApplicationSettings, WebApps_UpdateApplicationSettings
# verifies(L2): azure/web: WebApps_ListConnectionStrings, WebApps_UpdateConnectionStrings
# verifies(L2): azure/web: WebApps_ListAzureStorageAccounts, WebApps_UpdateAzureStorageAccounts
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


@pytest.fixture
def app(web):
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"app{uuid.uuid4().hex[:8]}"
    web.web_apps.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    return rg, name


def test_site_configuration(web, app):
    rg, name = app
    cfg = web.web_apps.get_configuration(rg, name)
    assert cfg.number_of_workers == 1 and cfg.always_on is False and cfg.min_tls_version == "1.2"
    assert cfg.ftps_state == "FtpsOnly" and cfg.http20_enabled is False

    put = web.web_apps.create_or_update_configuration(
        rg, name, {"properties": {"alwaysOn": True, "linuxFxVersion": "NODE|20-lts", "numberOfWorkers": 2}})
    assert put.always_on is True and put.linux_fx_version == "NODE|20-lts" and put.number_of_workers == 2

    patched = web.web_apps.update_configuration(rg, name, {"properties": {"http20Enabled": True, "ftpsState": "Disabled"}})
    assert patched.http20_enabled is True and patched.ftps_state == "Disabled"
    assert patched.always_on is True and patched.linux_fx_version == "NODE|20-lts"

    got = web.web_apps.get_configuration(rg, name)
    assert got.http20_enabled is True and got.number_of_workers == 2
    assert web.web_apps.get(rg, name).site_config.linux_fx_version == "NODE|20-lts"

    web.web_apps.update_configuration(
        rg, name, {"properties": {"appSettings": [{"name": "K", "value": "secret-v"}],
                                  "connectionStrings": [{"name": "c", "connectionString": "secret-c", "type": "Custom"}]}})
    site_cfg = web.web_apps.get(rg, name).site_config
    assert not site_cfg.app_settings and not site_cfg.connection_strings
    assert site_cfg.linux_fx_version == "NODE|20-lts"
    cfg_now = web.web_apps.get_configuration(rg, name)
    assert cfg_now.linux_fx_version == "NODE|20-lts"

    missing = f"missing{uuid.uuid4().hex[:6]}"
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_configuration(rg, missing)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_configuration(rg, missing, {"properties": {"alwaysOn": True}})
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.create_or_update_configuration(rg, missing, {"properties": {"alwaysOn": True}})


def test_application_settings(web, app):
    rg, name = app
    assert web.web_apps.list_application_settings(rg, name).properties == {}
    web.web_apps.update_application_settings(rg, name, {"properties": {"A": "1", "B": "2"}})
    assert web.web_apps.list_application_settings(rg, name).properties == {"A": "1", "B": "2"}
    web.web_apps.update_application_settings(rg, name, {"properties": {"C": "3"}})
    assert web.web_apps.list_application_settings(rg, name).properties == {"C": "3"}

    seeded = f"seed{uuid.uuid4().hex[:8]}"
    web.web_apps.begin_create_or_update(rg, seeded, {
        "location": "eastus", "properties": {"siteConfig": {"appSettings": [{"name": "X", "value": "y"}]}}}).result()
    assert web.web_apps.list_application_settings(rg, seeded).properties == {"X": "y"}
    assert web.web_apps.get_configuration(rg, seeded).number_of_workers == 1

    missing = f"missing{uuid.uuid4().hex[:6]}"
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.list_application_settings(rg, missing)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_application_settings(rg, missing, {"properties": {"A": "1"}})


def test_connection_strings(web, app):
    rg, name = app
    assert web.web_apps.list_connection_strings(rg, name).properties == {}
    web.web_apps.update_connection_strings(rg, name, {"properties": {
        "db": {"value": "Server=tcp:x", "type": "SQLAzure"}, "cache": {"value": "redis:6380", "type": "Custom"}}})
    got = web.web_apps.list_connection_strings(rg, name).properties
    assert got["db"].value == "Server=tcp:x" and got["db"].type == "SQLAzure"
    assert got["cache"].value == "redis:6380" and got["cache"].type == "Custom"
    web.web_apps.update_connection_strings(rg, name, {"properties": {"db": {"value": "Server=tcp:y", "type": "SQLAzure"}}})
    assert list(web.web_apps.list_connection_strings(rg, name).properties) == ["db"]
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.list_connection_strings(rg, f"missing{uuid.uuid4().hex[:6]}")


def test_azure_storage_accounts(web, app):
    rg, name = app
    assert web.web_apps.list_azure_storage_accounts(rg, name).properties == {}
    mount = {"type": "AzureFiles", "accountName": "acct", "shareName": "share", "accessKey": "k", "mountPath": "/data"}
    web.web_apps.update_azure_storage_accounts(rg, name, {"properties": {"data": mount}})
    got = web.web_apps.list_azure_storage_accounts(rg, name).properties["data"]
    assert got.account_name == "acct" and got.share_name == "share" and got.mount_path == "/data"
    assert got.type == "AzureFiles"
    web.web_apps.update_azure_storage_accounts(rg, name, {"properties": {}})
    assert web.web_apps.list_azure_storage_accounts(rg, name).properties == {}
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_azure_storage_accounts(rg, f"missing{uuid.uuid4().hex[:6]}", {"properties": {}})


def test_settings_do_not_outlive_the_site(web, app):
    rg, name = app
    web.web_apps.update_application_settings(rg, name, {"properties": {"A": "1"}})
    web.web_apps.update_configuration(rg, name, {"properties": {"alwaysOn": True}})
    web.web_apps.delete(rg, name)
    web.web_apps.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    assert web.web_apps.list_application_settings(rg, name).properties == {}
    assert web.web_apps.get_configuration(rg, name).always_on is False
