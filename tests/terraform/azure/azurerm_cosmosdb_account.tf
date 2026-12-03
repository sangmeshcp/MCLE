# verifies(L1): azure/cosmosdb: DatabaseAccounts_CheckNameExists, DatabaseAccounts_CreateOrUpdate, DatabaseAccounts_Get, DatabaseAccounts_Delete, DatabaseAccounts_ListKeys, DatabaseAccounts_ListReadOnlyKeys, DatabaseAccounts_ListConnectionStrings

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_cosmosdb_account" "test" {
  name                = "mcle-cosmos"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  offer_type          = "Standard"
  consistency_policy {
    consistency_level = "Session"
  }
  geo_location {
    location          = azurerm_resource_group.rg.location
    failover_priority = 0
  }
}
