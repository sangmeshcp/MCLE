# verifies(L1): azure/appinsights: Workbooks_CreateOrUpdate, Workbooks_Get, Workbooks_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_application_insights_workbook" "test" {
  name                = "85b3e8bb-fc93-40be-83f2-98f6bec18ba0"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location
  display_name        = "MCLE workbook"
  data_json = jsonencode({
    version = "Notebook/1.0"
    items = [{
      type    = 1
      content = { json = "Test2022" }
      name    = "text - 0"
    }]
    isLocked            = false
    fallbackResourceIds = ["Azure Monitor"]
  })
  tags = { env = "dev" }
}
