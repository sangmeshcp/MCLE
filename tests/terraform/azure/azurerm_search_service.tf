# verifies(L1): azure/search: Services_CreateOrUpdate, Services_Get, Services_Delete, AdminKeys_Get, QueryKeys_ListBySearchService

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_search_service" "search" {
  name                = "mcle-tf-search"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location
  sku                 = "basic"
  replica_count       = 1
  partition_count     = 1
}
