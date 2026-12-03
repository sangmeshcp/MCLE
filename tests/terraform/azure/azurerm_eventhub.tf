# verifies(L1): azure/eventhub: EventHubs_CreateOrUpdate, EventHubs_Get, EventHubs_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_eventhub_namespace" "ns" {
  name                = "mcle-ehns"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "Standard"
}

resource "azurerm_eventhub" "test" {
  name              = "mcle-hub"
  namespace_id      = azurerm_eventhub_namespace.ns.id
  partition_count   = 2
  message_retention = 1
}
