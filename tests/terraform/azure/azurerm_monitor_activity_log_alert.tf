# verifies(L1): azure/monitor: ActivityLogAlerts_CreateOrUpdate, ActivityLogAlerts_Get, ActivityLogAlerts_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_monitor_action_group" "ag" {
  name                = "mcle-ag"
  resource_group_name = azurerm_resource_group.rg.name
  short_name          = "mcleag"

  email_receiver {
    name          = "oncall"
    email_address = "oncall@example.com"
  }

  webhook_receiver {
    name                    = "hook"
    service_uri             = "http://127.0.0.1:9/hook"
    use_common_alert_schema = true
  }
}

resource "azurerm_monitor_activity_log_alert" "test" {
  name                = "mcle-activity"
  resource_group_name = azurerm_resource_group.rg.name
  location            = "global"
  scopes              = [azurerm_resource_group.rg.id]

  criteria {
    category = "Administrative"
  }

  action {
    action_group_id = azurerm_monitor_action_group.ag.id
  }
}
