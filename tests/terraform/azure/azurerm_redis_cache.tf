# verifies(L1): azure/redis: Redis_Create, Redis_Get, Redis_ListKeys, Redis_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_redis_cache" "test" {
  name                = "mcle-redis"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  capacity            = 0
  family              = "C"
  sku_name            = "Basic"
}