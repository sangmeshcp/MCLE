# verifies(L1): azure/blob: BlockBlob_Upload, Blob_GetProperties, Blob_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_storage_account" "sa" {
  name                     = "mcletfblobstore"
  resource_group_name      = azurerm_resource_group.rg.name
  location                 = azurerm_resource_group.rg.location
  account_tier             = "Standard"
  account_replication_type = "LRS"
}

resource "azurerm_storage_container" "c" {
  name               = "data"
  storage_account_id = azurerm_storage_account.sa.id
}

resource "azurerm_storage_blob" "test" {
  name                 = "hello.txt"
  storage_container_id = azurerm_storage_container.c.id
  type                 = "Block"
  source_content       = "hello from mcle"
  content_type         = "text/plain"
  metadata = {
    owner = "mcle"
  }
}
