# verifies(L1): azure/sql: Databases_CreateOrUpdate, Databases_Get, Databases_Delete, LongTermRetentionPolicies_Get, BackupShortTermRetentionPolicies_Get, DatabaseSecurityAlertPolicies_Get, TransparentDataEncryptions_Get, ReplicationLinks_ListByDatabase

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_mssql_server" "sql" {
  name                         = "mcle-sql"
  location                     = azurerm_resource_group.rg.location
  resource_group_name          = azurerm_resource_group.rg.name
  version                      = "12.0"
  administrator_login          = "mcleadmin"
  administrator_login_password = "P@ssw0rd-1234"
}

resource "azurerm_mssql_database" "test" {
  name      = "mcle-db"
  server_id = azurerm_mssql_server.sql.id
  sku_name  = "S0"
}
