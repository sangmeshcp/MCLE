# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get, Resources_ListByResourceGroup, Resources_ListBySubscriptionAndType

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_log_analytics_workspace" "test" {
  name                = "mcle-law"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "PerGB2018"
  retention_in_days   = 30
}