# verifies(L1): azure/web: CheckNameAvailability, WebApps_CreateOrUpdate, WebApps_Get, WebApps_Delete, WebApps_GetConfiguration, WebApps_ListApplicationSettings, WebApps_ListConnectionStrings, WebApps_GetAuthSettings, WebApps_GetBackupConfiguration, WebApps_GetDiagnosticLogsConfiguration, WebApps_ListSlotConfigurationNames, WebApps_ListAzureStorageAccounts, WebApps_ListPublishingCredentials, WebApps_GetFtpAllowed, WebApps_GetScmAllowed

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_service_plan" "plan" {
  name                = "mcle-plan"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  os_type             = "Linux"
  sku_name            = "B1"
}

resource "azurerm_linux_web_app" "test" {
  name                = "mcle-web"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  service_plan_id     = azurerm_service_plan.plan.id
  site_config {}
}
