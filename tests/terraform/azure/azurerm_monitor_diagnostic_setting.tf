# verifies(L1): azure/arm: Resources_CreateOrUpdate, Resources_Delete, Resources_Get

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_log_analytics_workspace" "law" {
  name                = "mcle-law"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "PerGB2018"
}

resource "azurerm_network_security_group" "nsg" {
  name                = "mcle-nsg"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
}

resource "azurerm_monitor_diagnostic_setting" "test" {
  name                       = "mcle-diag"
  target_resource_id         = azurerm_network_security_group.nsg.id
  log_analytics_workspace_id = azurerm_log_analytics_workspace.law.id
  enabled_log {
    category = "NetworkSecurityGroupEvent"
  }
}
