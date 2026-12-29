# verifies(L1): azure/logic: Workflows_CreateOrUpdate, Workflows_Get, Workflows_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_logic_app_workflow" "flow" {
  name                = "mcle-tf-flow"
  resource_group_name = azurerm_resource_group.rg.name
  location            = azurerm_resource_group.rg.location
}
