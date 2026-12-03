# verifies(L1): azure/arm: Resources_ListByResourceGroup
# verifies(L1): azure/authorization: RoleAssignments_Create, RoleAssignments_Delete, RoleAssignments_Get, RoleDefinitions_Get, RoleDefinitions_List
# verifies(L1): azure/msi: UserAssignedIdentities_CreateOrUpdate, UserAssignedIdentities_Delete, UserAssignedIdentities_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_user_assigned_identity" "id" {
  name                = "mcle-id"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_role_assignment" "test" {
  scope                = azurerm_resource_group.rg.id
  role_definition_name = "Reader"
  principal_id         = azurerm_user_assigned_identity.id.principal_id
}