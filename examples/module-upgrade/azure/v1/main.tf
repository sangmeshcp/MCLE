terraform {
  required_providers {
    azurerm = { source = "hashicorp/azurerm" }
  }
}

resource "azurerm_resource_group" "app" {
  name     = "orders"
  location = "eastus"
}

resource "azurerm_virtual_network" "app" {
  name                = "orders-vnet"
  location            = azurerm_resource_group.app.location
  resource_group_name = azurerm_resource_group.app.name
  address_space       = ["10.0.0.0/16"]
  tags                = { release = "v1" }
}

resource "azurerm_network_security_group" "app" {
  name                = "orders-nsg"
  location            = azurerm_resource_group.app.location
  resource_group_name = azurerm_resource_group.app.name
}

resource "azurerm_route_table" "app" {
  name                = "orders-routes"
  location            = azurerm_resource_group.app.location
  resource_group_name = azurerm_resource_group.app.name
}
