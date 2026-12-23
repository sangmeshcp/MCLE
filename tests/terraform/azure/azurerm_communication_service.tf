# verifies(L1): azure/communication: CommunicationServices_CreateOrUpdate, CommunicationServices_Get, CommunicationServices_Delete, CommunicationServices_ListKeys
resource "azurerm_resource_group" "rg" {
  name     = "tf-acs"
  location = "eastus"
}

resource "azurerm_communication_service" "acs" {
  name                = "tf-acs-one"
  resource_group_name = azurerm_resource_group.rg.name
  data_location       = "Europe"
  tags                = { env = "test" }
}
