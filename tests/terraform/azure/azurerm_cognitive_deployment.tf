# verifies(L1): azure/cognitiveservices: Deployments_CreateOrUpdate, Deployments_Get, Deployments_Delete

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_cognitive_account" "acct" {
  name                = "mcle-openai"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  kind                = "OpenAI"
  sku_name            = "S0"
}

resource "azurerm_cognitive_deployment" "test" {
  name                 = "gpt"
  cognitive_account_id = azurerm_cognitive_account.acct.id

  model {
    format  = "OpenAI"
    name    = "gpt-4o-mini"
    version = "2024-07-18"
  }

  sku {
    name     = "Standard"
    capacity = 1
  }
}
