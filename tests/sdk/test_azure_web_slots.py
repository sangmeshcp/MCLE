# verifies(L2): azure/web: WebApps_GetConfigurationSlot, WebApps_CreateOrUpdateConfigurationSlot, WebApps_UpdateConfigurationSlot, WebApps_ListApplicationSettingsSlot, WebApps_UpdateApplicationSettingsSlot, WebApps_ListConnectionStringsSlot, WebApps_UpdateConnectionStringsSlot, WebApps_GetAuthSettingsSlot, WebApps_UpdateAuthSettingsSlot, WebApps_GetAuthSettingsV2Slot, WebApps_UpdateAuthSettingsV2Slot, WebApps_GetBackupConfigurationSlot, WebApps_UpdateBackupConfigurationSlot, WebApps_DeleteBackupConfigurationSlot, WebApps_GetDiagnosticLogsConfigurationSlot, WebApps_UpdateDiagnosticLogsConfigSlot, WebApps_ListAzureStorageAccountsSlot, WebApps_UpdateAzureStorageAccountsSlot, WebApps_GetFtpAllowedSlot, WebApps_UpdateFtpAllowedSlot, WebApps_GetScmAllowedSlot, WebApps_UpdateScmAllowedSlot, WebApps_StartSlot, WebApps_StopSlot, WebApps_RestartSlot, WebApps_ListPublishingCredentialsSlot, WebApps_ListHostKeysSlot, WebApps_ListFunctionKeysSlot, WebApps_SyncFunctionTriggersSlot, WebApps_ListFunctionSecrets, WebApps_CreateOrUpdateHostSecret, WebApps_DeleteHostSecret, WebApps_CreateOrUpdateFunctionSecret, WebApps_DeleteFunctionSecret, WebApps_ListFunctionSecretsSlot, WebApps_CreateOrUpdateHostSecretSlot, WebApps_DeleteHostSecretSlot, WebApps_CreateOrUpdateFunctionSecretSlot, WebApps_DeleteFunctionSecretSlot, WebApps_SwapSlotWithProduction, WebApps_SwapSlotSlot, WebApps_CreateOrUpdateSlot, WebApps_GetSlot, WebApps_UpdateSlot, WebApps_DeleteSlot, WebApps_ListSlots
import uuid

import pytest
from azure.core.exceptions import HttpResponseError, ResourceNotFoundError
from azure.core.pipeline.policies import SansIOHTTPPolicy
from azure.mgmt.web import WebSiteManagementClient

SUB = "00000000-0000-0000-0000-000000000000"


class _Bearer(SansIOHTTPPolicy):
    def on_request(self, request):
        request.http_request.headers["Authorization"] = "Bearer e30.eyJvaWQiOiJ0ZXN0In0."


class _Unused:
    def get_token(self, *args, **kwargs):
        raise RuntimeError("not used")


@pytest.fixture
def app(mcle):
    web = WebSiteManagementClient(_Unused(), SUB, base_url=mcle, authentication_policy=_Bearer()).web_apps
    rg, name = f"rg{uuid.uuid4().hex[:8]}", f"app{uuid.uuid4().hex[:10]}"
    web.begin_create_or_update(rg, name, {"location": "eastus"}).result()
    slot = web.begin_create_or_update_slot(rg, name, "staging", {"location": "eastus"}).result()
    assert slot.name == f"{name}/staging" and slot.default_host_name == f"{name}-staging.azurewebsites.net"
    return web, rg, name


def test_slot_lifecycle_and_settings(app):
    web, rg, name = app
    at = (rg, name, "staging")
    assert [s.name for s in web.list_slots(rg, name)] == [f"{name}/staging"]
    assert [s.name for s in web.list_by_resource_group(rg)] == [name]
    assert web.update_slot(*at, {"properties": {"httpsOnly": True}}).https_only
    web.stop_slot(*at)
    assert web.get_slot(*at).state == "Stopped" and web.get(rg, name).state == "Running"
    web.start_slot(*at)
    web.restart_slot(*at)

    web.update_application_settings_slot(*at, {"properties": {"A": "slot"}})
    assert web.list_application_settings_slot(*at).properties == {"A": "slot"}
    assert not web.list_application_settings(rg, name).properties
    web.update_connection_strings_slot(*at, {"properties": {"db": {"value": "x", "type": "Custom"}}})
    assert web.list_connection_strings_slot(*at).properties["db"].value == "x"
    web.create_or_update_configuration_slot(*at, {"properties": {"alwaysOn": True}})
    web.update_configuration_slot(*at, {"properties": {"http20Enabled": True}})
    config = web.get_configuration_slot(*at)
    assert config.always_on and config.http20_enabled and not web.get_configuration(rg, name).always_on

    web.update_auth_settings_slot(*at, {"properties": {"enabled": True}})
    assert web.get_auth_settings_slot(*at).enabled
    web.update_auth_settings_v2_slot(*at, {"properties": {"platform": {"enabled": True}}})
    assert web.get_auth_settings_v2_slot(*at).platform.enabled
    web.update_diagnostic_logs_config_slot(*at, {"properties": {"detailedErrorMessages": {"enabled": True}}})
    assert web.get_diagnostic_logs_configuration_slot(*at).detailed_error_messages.enabled
    web.update_azure_storage_accounts_slot(*at, {"properties": {"m": {"accountName": "a"}}})
    assert web.list_azure_storage_accounts_slot(*at).properties["m"].account_name == "a"
    with pytest.raises(ResourceNotFoundError):
        web.get_backup_configuration_slot(*at)
    web.update_backup_configuration_slot(*at, {"properties": {"storageAccountUrl": "https://a/b"}})
    web.delete_backup_configuration_slot(*at)
    for kind in ("ftp", "scm"):
        getattr(web, f"update_{kind}_allowed_slot")(*at, {"properties": {"allow": False}})
        assert not getattr(web, f"get_{kind}_allowed_slot")(*at).allow
    assert web.begin_list_publishing_credentials_slot(*at).result().publishing_password

    web.begin_delete_slot(*at) if hasattr(web, "begin_delete_slot") else web.delete_slot(*at)
    with pytest.raises(ResourceNotFoundError):
        web.get_slot(*at)


def test_swap_keeps_sticky_settings(app):
    web, rg, name = app
    web.update_slot_configuration_names(rg, name, {"properties": {"appSettingNames": ["STICKY"]}})
    web.update_application_settings(rg, name, {"properties": {"V": "blue", "STICKY": "prod"}})
    web.update_application_settings_slot(rg, name, "staging", {"properties": {"V": "green", "STICKY": "stage"}})
    web.begin_swap_slot_with_production(rg, name, {"targetSlot": "staging", "preserveVnet": True}).result()
    assert web.list_application_settings(rg, name).properties == {"V": "green", "STICKY": "prod"}
    assert web.list_application_settings_slot(rg, name, "staging").properties == {"V": "blue", "STICKY": "stage"}
    web.begin_swap_slot(rg, name, "staging", {"targetSlot": "production", "preserveVnet": True}).result()
    assert web.list_application_settings(rg, name).properties["V"] == "blue"
    with pytest.raises(HttpResponseError):
        web.begin_swap_slot_with_production(rg, name, {"targetSlot": "absent", "preserveVnet": True}).result()


@pytest.mark.parametrize("slot", [(), ("staging",)], ids=["production", "slot"])
def test_host_and_function_keys(app, slot):
    web, rg, name = app
    at = (rg, name, *slot)
    end = "_slot" if slot else ""

    def call(operation, *args):
        return getattr(web, operation + end)(*args)

    before = call("list_host_keys", *at)
    call("create_or_update_host_secret", rg, name, "functionKeys", "ci", *slot, {"name": "ci", "value": "v1"})
    assert call("list_host_keys", *at).function_keys == {**before.function_keys, "ci": "v1"}
    call("delete_host_secret", rg, name, "functionKeys", "ci", *slot)
    assert call("list_host_keys", *at).function_keys == before.function_keys
    with pytest.raises(ResourceNotFoundError):
        call("delete_host_secret", rg, name, "functionKeys", "ci", *slot)
    call("create_or_update_function_secret", rg, name, "hello", "mine", *slot, {"name": "mine", "value": "v2"})
    assert call("list_function_keys", rg, name, "hello", *slot).properties["mine"] == "v2"
    assert call("list_function_secrets", rg, name, "hello", *slot).key
    call("delete_function_secret", rg, name, "hello", "mine", *slot)
    assert "mine" not in call("list_function_keys", rg, name, "hello", *slot).properties
    if slot:
        web.sync_function_triggers_slot(*at)
