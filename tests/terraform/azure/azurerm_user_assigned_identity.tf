# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get, Resources_ListByResourceGroup

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_user_assigned_identity" "test" {
  name                = "mcle-id"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}