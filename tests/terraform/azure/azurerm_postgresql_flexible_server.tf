# verifies(L1): azure/postgresql: Servers_CreateOrUpdate, Servers_Get, Servers_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_postgresql_flexible_server" "test" {
  name                          = "mcle-pg"
  resource_group_name           = azurerm_resource_group.rg.name
  location                      = azurerm_resource_group.rg.location
  version                       = "16"
  administrator_login           = "mcleadmin"
  administrator_password        = "P@ssw0rd-1234"
  sku_name                      = "B_Standard_B1ms"
  storage_mb                    = 32768
  public_network_access_enabled = true
  zone                          = "1"
}
