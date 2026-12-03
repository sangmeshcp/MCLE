# verifies(L1): azure/arm: Resources_ListByResourceGroup
# verifies(L1): azure/privatedns: PrivateZones_CreateOrUpdate, PrivateZones_Delete, PrivateZones_Get, RecordSets_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_private_dns_zone" "test" {
  name                = "mcle.internal"
  resource_group_name = azurerm_resource_group.rg.name
}