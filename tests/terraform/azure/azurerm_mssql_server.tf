# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Get, Resources_ListByResourceGroup
# verifies(L1): azure/sql: Servers_CreateOrUpdate, Servers_Get, Servers_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_mssql_server" "test" {
  name                         = "mcle-sql"
  location                     = azurerm_resource_group.rg.location
  resource_group_name          = azurerm_resource_group.rg.name
  version                      = "12.0"
  administrator_login          = "mcleadmin"
  administrator_login_password = "P@ssw0rd-1234"
}