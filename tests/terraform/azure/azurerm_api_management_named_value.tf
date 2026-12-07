# verifies(L1): azure/apimanagement: ApiManagementService_CreateOrUpdate, ApiManagementService_Get, ApiManagementService_Delete
# verifies(L1): azure/apimanagement: NamedValue_CreateOrUpdate, NamedValue_Get, NamedValue_Delete
# verifies(L1): azure/apimanagement: DeletedServices_GetByName, DeletedServices_Purge, DelegationSettings_Get, SignInSettings_Get, SignUpSettings_Get, TenantAccess_ListSecrets, Policy_Get, SignInSettings_CreateOrUpdate, SignUpSettings_CreateOrUpdate

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_api_management" "apim" {
  name                = "mcle-apim"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  publisher_name      = "MCLE"
  publisher_email     = "ops@example.com"
  sku_name            = "Developer_1"
}

resource "azurerm_api_management_named_value" "test" {
  name                = "backend-url"
  resource_group_name = azurerm_resource_group.rg.name
  api_management_name = azurerm_api_management.apim.name
  display_name        = "BackendUrl"
  value               = "https://backend.example.com"
  tags                = ["env"]
}
