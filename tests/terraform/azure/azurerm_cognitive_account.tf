# verifies(L1): azure/cognitiveservices: Accounts_Create, Accounts_Get, Accounts_Delete, Accounts_ListKeys
# verifies(L1): azure/cognitiveservices: DeletedAccounts_Get, DeletedAccounts_Purge

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_cognitive_account" "test" {
  name                  = "mcle-openai"
  location              = azurerm_resource_group.rg.location
  resource_group_name   = azurerm_resource_group.rg.name
  kind                  = "OpenAI"
  sku_name              = "S0"
  custom_subdomain_name = "mcle-openai"
  tags                  = { env = "dev" }
}
