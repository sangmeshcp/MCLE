# verifies(L1): azure/servicebus: Subscriptions_CreateOrUpdate, Subscriptions_Get, Subscriptions_Delete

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

resource "azurerm_servicebus_topic" "topic" {
  name         = "mcle-topic"
  namespace_id = azurerm_servicebus_namespace.ns.id
}

resource "azurerm_servicebus_subscription" "test" {
  name               = "mcle-sub"
  topic_id           = azurerm_servicebus_topic.topic.id
  max_delivery_count = 10
}
