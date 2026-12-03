# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get, Resources_ListByResourceGroup

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_management_lock" "test" {
  name       = "mcle-lock"
  scope      = azurerm_resource_group.rg.id
  lock_level = "CanNotDelete"
}