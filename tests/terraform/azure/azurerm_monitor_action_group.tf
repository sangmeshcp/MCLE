# verifies(L1): azure/monitor: ActionGroups_CreateOrUpdate, ActionGroups_Get, ActionGroups_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_monitor_action_group" "test" {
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
