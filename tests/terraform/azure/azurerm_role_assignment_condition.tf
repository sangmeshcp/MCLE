# verifies(L1): azure/authorization: RoleAssignments_Create, RoleAssignments_Delete, RoleAssignments_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf-abac"
  location = "eastus"
}

resource "azurerm_user_assigned_identity" "id" {
  name                = "mcle-abac"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_role_assignment" "test" {
  scope                = azurerm_resource_group.rg.id
  role_definition_name = "Storage Blob Data Reader"
  principal_id         = azurerm_user_assigned_identity.id.principal_id
  condition_version    = "2.0"
  condition            = "((!(ActionMatches{'Microsoft.Storage/storageAccounts/blobServices/containers/blobs/read'})) OR (@Resource[Microsoft.Storage/storageAccounts/blobServices/containers:name] StringEquals 'logs'))"
}
