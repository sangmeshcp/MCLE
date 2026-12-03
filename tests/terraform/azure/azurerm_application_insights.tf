# verifies(L1): azure/appinsights: Components_CreateOrUpdate, Components_Get, Components_Delete, ComponentCurrentBillingFeatures_Get, ComponentCurrentBillingFeatures_Update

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

resource "azurerm_application_insights" "test" {
  name                = "mcle-ai"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  workspace_id        = azurerm_log_analytics_workspace.law.id
  application_type    = "web"
}