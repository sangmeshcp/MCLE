# verifies(L1): azure/loganalytics: SavedSearches_CreateOrUpdate, SavedSearches_Get, SavedSearches_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_log_analytics_workspace" "law" {
  name                = "mcle-law"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "PerGB2018"
}

resource "azurerm_log_analytics_saved_search" "test" {
  name                       = "mcle-errors"
  log_analytics_workspace_id = azurerm_log_analytics_workspace.law.id
  category                   = "exampleCategory"
  display_name               = "Errors"
  query                      = "AzureActivity | where Level == 'Error'"
  function_alias             = "errors"
  tags                       = { env = "dev" }
}
