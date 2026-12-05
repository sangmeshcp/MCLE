# verifies(L1): azure/arm: ResourceGroups_CreateOrUpdate, ResourceGroups_Get, ResourceGroups_Delete
# verifies(L1): azure/entra: openidConfiguration, token
# verifies(L1): azure/storage: StorageAccounts_Create, StorageAccounts_GetProperties, StorageAccounts_ListByResourceGroup, StorageAccounts_Delete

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

data "azapi_resource" "sa" {
  type      = "Microsoft.Storage/storageAccounts@2023-05-01"
  name      = azapi_resource.sa.name
  parent_id = azapi_resource.rg.id
}

data "azapi_resource_list" "accounts" {
  type                   = "Microsoft.Storage/storageAccounts@2023-05-01"
  parent_id              = azapi_resource.rg.id
  response_export_values = ["value"]
  depends_on             = [azapi_resource.sa]
}
