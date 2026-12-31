# verifies(L1): azure/synapse: Workspaces_CreateOrUpdate, Workspaces_Get, Workspaces_Delete, SqlPools_Create, BigDataPools_CreateOrUpdate, IpFirewallRules_CreateOrUpdate

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_synapse_workspace" "workspace" {
  name                                 = "mcletfsyn"
  resource_group_name                  = azurerm_resource_group.rg.name
  location                             = azurerm_resource_group.rg.location
  storage_data_lake_gen2_filesystem_id = "https://mcletfstore.dfs.core.windows.net/data"
  sql_administrator_login              = "sqladmin"
  sql_administrator_login_password     = "P@ssw0rd-1234"
  identity {
    type = "SystemAssigned"
  }
}

resource "azurerm_synapse_sql_pool" "pool" {
  name                 = "pool"
  synapse_workspace_id = azurerm_synapse_workspace.workspace.id
  sku_name             = "DW100c"
  create_mode          = "Default"
  storage_account_type = "GRS"
}

resource "azurerm_synapse_spark_pool" "spark" {
  name                 = "spark"
  synapse_workspace_id = azurerm_synapse_workspace.workspace.id
  node_size_family     = "MemoryOptimized"
  node_size            = "Small"
  node_count           = 3
  spark_version        = "3.4"
}

resource "azurerm_synapse_firewall_rule" "all" {
  name                 = "all"
  synapse_workspace_id = azurerm_synapse_workspace.workspace.id
  start_ip_address     = "0.0.0.0"
  end_ip_address       = "255.255.255.255"
}
