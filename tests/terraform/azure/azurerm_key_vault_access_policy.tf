# verifies(L1): azure/keyvault: Vaults_UpdateAccessPolicy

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
  rbac_authorization_enabled = false
}

resource "azurerm_key_vault_access_policy" "test" {
  key_vault_id       = azurerm_key_vault.kv.id
  tenant_id          = data.azurerm_client_config.current.tenant_id
  object_id          = "11111111-1111-1111-1111-111111111111"
  secret_permissions = ["Get", "List"]
  key_permissions    = ["Get"]
}
