# verifies(L1): azure/storage: StorageAccounts_Create, StorageAccounts_GetProperties, StorageAccounts_Delete, StorageAccounts_ListKeys, BlobServices_GetServiceProperties, FileServices_GetServiceProperties, StorageAccounts_GetCustomerInitiatedMigration

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_storage_account" "test" {
  name                     = "mcletfstorage"
  resource_group_name      = azurerm_resource_group.rg.name
  location                 = azurerm_resource_group.rg.location
  account_tier             = "Standard"
  account_replication_type = "GRS"
  tags = {
    env = "dev"
  }
}
