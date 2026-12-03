# verifies(L1): azure/servicebus: Queues_CreateOrUpdate, Queues_Get, Queues_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_servicebus_namespace" "ns" {
  name                = "mcle-sbns"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "Standard"
}

resource "azurerm_servicebus_queue" "test" {
  name         = "mcle-queue"
  namespace_id = azurerm_servicebus_namespace.ns.id
}
