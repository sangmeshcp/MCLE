# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get, Resources_ListByResourceGroup
# verifies(L1): azure/privatedns: PrivateZones_CreateOrUpdate, PrivateZones_Delete, PrivateZones_Get, RecordSets_Get, VirtualNetworkLinks_CreateOrUpdate, VirtualNetworkLinks_Delete, VirtualNetworkLinks_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_virtual_network" "vnet" {
  name                = "mcle-vnet"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  address_space       = ["10.0.0.0/16"]
}

resource "azurerm_private_dns_zone" "zone" {
  name                = "mcle.internal"
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_private_dns_zone_virtual_network_link" "test" {
  name                = "mcle-link"
  private_dns_zone_id = azurerm_private_dns_zone.zone.id
  virtual_network_id  = azurerm_virtual_network.vnet.id
}
