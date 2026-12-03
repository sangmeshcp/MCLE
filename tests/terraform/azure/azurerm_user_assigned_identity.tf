# verifies(L1): azure/msi: UserAssignedIdentities_CreateOrUpdate, UserAssignedIdentities_Get, UserAssignedIdentities_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_user_assigned_identity" "test" {
  name                = "mcle-id"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}