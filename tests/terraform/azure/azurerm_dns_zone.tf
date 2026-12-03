# verifies(L1): azure/arm: Resources_ListByResourceGroup
# verifies(L1): azure/dns: RecordSets_Get, Zones_CreateOrUpdate, Zones_Delete, Zones_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_dns_zone" "test" {
  name                = "mcle.example.com"
  resource_group_name = azurerm_resource_group.rg.name
}