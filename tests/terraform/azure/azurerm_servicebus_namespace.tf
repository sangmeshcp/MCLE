# verifies(L1): azure/servicebus: Namespaces_CreateOrUpdate, Namespaces_Get, Namespaces_Delete, Namespaces_GetNetworkRuleSet, Namespaces_ListKeys

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_servicebus_namespace" "test" {
  name                = "mcle-sbns"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "Standard"
}
