# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get, Resources_ListByResourceGroup

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_monitor_action_group" "test" {
  name                = "mcle-ag"
  resource_group_name = azurerm_resource_group.rg.name
  short_name          = "mcleag"
}