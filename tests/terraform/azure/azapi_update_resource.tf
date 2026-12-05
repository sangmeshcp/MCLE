# verifies(L1): azure/storage: StorageAccounts_Create, StorageAccounts_GetProperties, StorageAccounts_Delete

terraform {
  required_providers {
    azapi = { source = "Azure/azapi" }
  }
}

provider "azapi" {
  subscription_id = "00000000-0000-0000-0000-000000000000"
  tenant_id       = "00000000-0000-0000-0000-000000000001"
  client_id       = "mcle"
  client_secret   = "mcle"
}

resource "azapi_resource" "rg" {
  type      = "Microsoft.Resources/resourceGroups@2021-04-01"
  name      = "mcle-azapi"
  location  = "westeurope"
  parent_id = "/subscriptions/00000000-0000-0000-0000-000000000000"
}

resource "azapi_resource" "sa" {
  type      = "Microsoft.Storage/storageAccounts@2023-05-01"
  name      = "mcleazapi001"
  parent_id = azapi_resource.rg.id
  location  = "westeurope"
  body = {
    kind       = "StorageV2"
    sku        = { name = "Standard_LRS" }
    properties = { minimumTlsVersion = "TLS1_2" }
  }
  tags                   = { env = "dev" }
  response_export_values = ["properties.primaryEndpoints.blob"]
}

resource "azapi_update_resource" "sa" {
  type        = "Microsoft.Storage/storageAccounts@2023-05-01"
  resource_id = azapi_resource.sa.id
  body = {
    properties = { allowBlobPublicAccess = false }
  }
}
