# verifies(L1): azure/arm: Resources_ListByResourceGroup, Subscriptions_Get
# verifies(L1): azure/authorization: RoleDefinitions_CreateOrUpdate, RoleDefinitions_Delete, RoleDefinitions_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

data "azurerm_subscription" "current" {}

resource "azurerm_role_definition" "test" {
  name  = "mcle-role"
  scope = azurerm_resource_group.rg.id
  permissions {
    actions = ["Microsoft.Resources/subscriptions/resourceGroups/read"]
  }
  assignable_scopes = [azurerm_resource_group.rg.id]
}