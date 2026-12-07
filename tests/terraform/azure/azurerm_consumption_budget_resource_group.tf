# verifies(L1): azure/consumption: Budgets_CreateOrUpdate, Budgets_Get, Budgets_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_consumption_budget_resource_group" "test" {
  name              = "mcle-budget"
  resource_group_id = azurerm_resource_group.rg.id
  amount            = 1000
  time_grain        = "Monthly"

  time_period {
    start_date = "2026-12-01T00:00:00Z"
    end_date   = "2027-12-01T00:00:00Z"
  }

  notification {
    enabled        = true
    threshold      = 90
    operator       = "EqualTo"
    contact_emails = ["ops@example.com"]
  }
}
