# verifies(L1): azure/storage: BlobContainers_Create, BlobContainers_Get, BlobContainers_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_storage_account" "sa" {
  name                     = "mcletfstorage"
  resource_group_name      = azurerm_resource_group.rg.name
  location                 = azurerm_resource_group.rg.location
  account_tier             = "Standard"
  account_replication_type = "LRS"
}

resource "azurerm_storage_container" "test" {
  name                  = "data"
  storage_account_id    = azurerm_storage_account.sa.id
  container_access_type = "private"
}
