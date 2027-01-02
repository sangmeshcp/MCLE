# verifies(L1): azure/monitor: MetricAlerts_CreateOrUpdate, MetricAlerts_Get, MetricAlerts_Delete, ActionGroups_CreateOrUpdate

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_monitor_action_group" "ag" {
  name                = "mcle-ag"
  resource_group_name = azurerm_resource_group.rg.name
  short_name          = "mcleag"
}

resource "azurerm_service_plan" "plan" {
  name                = "mcle-plan"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  os_type             = "Linux"
  sku_name            = "B1"
}

resource "azurerm_monitor_metric_alert" "test" {
  name                = "mcle-alert"
  resource_group_name = azurerm_resource_group.rg.name
  scopes              = [azurerm_service_plan.plan.id]
  criteria {
    metric_namespace = "Microsoft.Web/serverfarms"
    metric_name      = "CpuPercentage"
    aggregation      = "Average"
    operator         = "GreaterThan"
    threshold        = 80
  }
  action {
    action_group_id = azurerm_monitor_action_group.ag.id
  }
}
