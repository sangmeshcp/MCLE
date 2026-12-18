# verifies(L2): azure/web: WebApps_GetAuthSettings, WebApps_UpdateAuthSettings, WebApps_GetAuthSettingsV2, WebApps_UpdateAuthSettingsV2
# verifies(L2): azure/web: WebApps_GetBackupConfiguration, WebApps_UpdateBackupConfiguration, WebApps_DeleteBackupConfiguration
# verifies(L2): azure/web: WebApps_GetDiagnosticLogsConfiguration, WebApps_UpdateDiagnosticLogsConfig
# verifies(L2): azure/web: WebApps_ListSlotConfigurationNames, WebApps_UpdateSlotConfigurationNames
# verifies(L2): azure/web: WebApps_GetFtpAllowed, WebApps_UpdateFtpAllowed, WebApps_GetScmAllowed, WebApps_UpdateScmAllowed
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


def missing():
    return f"missing{uuid.uuid4().hex[:6]}"


def test_auth_settings(web, app):
    rg, name = app
    assert web.web_apps.get_auth_settings(rg, name).enabled is False
    out = web.web_apps.update_auth_settings(rg, name, {"properties": {
        "enabled": True, "unauthenticatedClientAction": "RedirectToLoginPage", "tokenStoreEnabled": True,
        "defaultProvider": "AzureActiveDirectory"}})
    assert out.enabled is True and out.default_provider == "AzureActiveDirectory"
    got = web.web_apps.get_auth_settings(rg, name)
    assert got.enabled is True and got.token_store_enabled is True
    assert got.unauthenticated_client_action == "RedirectToLoginPage"
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_auth_settings(rg, missing())
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_auth_settings(rg, missing(), {"properties": {"enabled": True}})


def test_auth_settings_v2(web, app):
    rg, name = app
    default = web.web_apps.get_auth_settings_v2(rg, name)
    assert default.platform.enabled is False and default.global_validation.require_authentication is False
    web.web_apps.update_auth_settings_v2(rg, name, {"properties": {
        "platform": {"enabled": True, "runtimeVersion": "~1"},
        "globalValidation": {"requireAuthentication": True, "unauthenticatedClientAction": "Return401"}}})
    got = web.web_apps.get_auth_settings_v2(rg, name)
    assert got.platform.enabled is True
    assert got.global_validation.require_authentication is True
    assert got.global_validation.unauthenticated_client_action == "Return401"
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_auth_settings_v2(rg, missing())
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_auth_settings_v2(rg, missing(), {"properties": {}})


def test_backup_configuration(web, app):
    rg, name = app
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_backup_configuration(rg, name)
    cfg = {"properties": {
        "storageAccountUrl": "https://acct.blob.core.windows.net/backups?sv=x", "backupName": "nightly",
        "enabled": True, "backupSchedule": {"frequencyInterval": 1, "frequencyUnit": "Day",
                                            "keepAtLeastOneBackup": True, "retentionPeriodInDays": 7}}}
    web.web_apps.update_backup_configuration(rg, name, cfg)
    got = web.web_apps.get_backup_configuration(rg, name)
    assert got.backup_name == "nightly" and got.enabled is True
    assert got.backup_schedule.frequency_unit == "Day" and got.backup_schedule.retention_period_in_days == 7
    web.web_apps.delete_backup_configuration(rg, name)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_backup_configuration(rg, name)
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_backup_configuration(rg, missing(), cfg)


def test_diagnostic_logs(web, app):
    rg, name = app
    default = web.web_apps.get_diagnostic_logs_configuration(rg, name)
    assert default.application_logs.file_system.level == "Off"
    assert default.http_logs.file_system.enabled is False
    web.web_apps.update_diagnostic_logs_config(rg, name, {"properties": {
        "applicationLogs": {"fileSystem": {"level": "Verbose"}},
        "httpLogs": {"fileSystem": {"retentionInMb": 50, "retentionInDays": 3, "enabled": True}},
        "detailedErrorMessages": {"enabled": True}}})
    got = web.web_apps.get_diagnostic_logs_configuration(rg, name)
    assert got.application_logs.file_system.level == "Verbose"
    assert got.http_logs.file_system.retention_in_mb == 50 and got.http_logs.file_system.enabled is True
    assert got.detailed_error_messages.enabled is True
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.get_diagnostic_logs_configuration(rg, missing())


def test_slot_configuration_names(web, app):
    rg, name = app
    assert web.web_apps.list_slot_configuration_names(rg, name).app_setting_names is None
    web.web_apps.update_slot_configuration_names(rg, name, {"properties": {
        "appSettingNames": ["STAGE"], "connectionStringNames": ["db"], "azureStorageConfigNames": ["data"]}})
    got = web.web_apps.list_slot_configuration_names(rg, name)
    assert got.app_setting_names == ["STAGE"] and got.connection_string_names == ["db"]
    assert got.azure_storage_config_names == ["data"]
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.list_slot_configuration_names(rg, missing())


def test_publishing_policies(web, app):
    rg, name = app
    assert web.web_apps.get_ftp_allowed(rg, name).allow is True
    assert web.web_apps.get_scm_allowed(rg, name).allow is True
    web.web_apps.update_ftp_allowed(rg, name, {"properties": {"allow": False}})
    assert web.web_apps.get_ftp_allowed(rg, name).allow is False
    assert web.web_apps.get_scm_allowed(rg, name).allow is True
    web.web_apps.update_scm_allowed(rg, name, {"properties": {"allow": False}})
    assert web.web_apps.get_scm_allowed(rg, name).allow is False
    for call in (web.web_apps.get_ftp_allowed, web.web_apps.get_scm_allowed):
        with pytest.raises(ResourceNotFoundError):
            call(rg, missing())
    with pytest.raises(ResourceNotFoundError):
        web.web_apps.update_ftp_allowed(rg, missing(), {"properties": {"allow": False}})
