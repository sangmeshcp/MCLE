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
  tags                = { release = "v2" }
}

resource "azurerm_network_security_group" "app" {
  name                = "orders-nsg-v2"
  location            = azurerm_resource_group.app.location
  resource_group_name = azurerm_resource_group.app.name
}

resource "azurerm_user_assigned_identity" "app" {
  name                = "orders-identity"
  location            = azurerm_resource_group.app.location
  resource_group_name = azurerm_resource_group.app.name
}
