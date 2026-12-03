# verifies(L1): azure/dns: Zones_CreateOrUpdate, Zones_Get, Zones_Delete, RecordSets_CreateOrUpdate, RecordSets_Get, RecordSets_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_dns_zone" "zone" {
  name                = "mcle.example.com"
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_dns_a_record" "test" {
  name                = "www"
  zone_name           = azurerm_dns_zone.zone.name
  resource_group_name = azurerm_resource_group.rg.name
  ttl                 = 300
  records             = ["10.0.0.10"]
}
