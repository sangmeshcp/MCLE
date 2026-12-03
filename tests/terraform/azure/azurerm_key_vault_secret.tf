# verifies(L1): azure/keyvaultdata: SetSecret, GetCurrentSecret, DeleteSecret, GetDeletedSecret, PurgeDeletedSecret

data "azurerm_client_config" "current" {}

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_key_vault" "kv" {
  name                       = "mcle-kv"
  location                   = azurerm_resource_group.rg.location
  resource_group_name        = azurerm_resource_group.rg.name
  tenant_id                  = data.azurerm_client_config.current.tenant_id
  sku_name                   = "standard"
  soft_delete_retention_days = 7
  rbac_authorization_enabled = true
}

resource "azurerm_key_vault_secret" "test" {
  name         = "db-password"
  value        = "s3cr3t"
  content_type = "text/plain"
  key_vault_id = azurerm_key_vault.kv.id
  tags = {
    env = "dev"
  }
}
