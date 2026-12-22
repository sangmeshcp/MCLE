# verifies(L1): azure/arm: Deployments_CreateOrUpdate, Deployments_Get, Deployments_Delete, Deployments_Validate, Deployments_ExportTemplate

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf-deploy"
  location = "eastus"
}

resource "azurerm_resource_group_template_deployment" "test" {
  name                = "app"
  resource_group_name = azurerm_resource_group.rg.name
  deployment_mode     = "Incremental"
  parameters_content  = jsonencode({ account = { value = "mcletfdeploy" } })
  template_content = jsonencode({
    "$schema"      = "https://schema.management.azure.com/schemas/2019-04-01/deploymentTemplate.json#"
    contentVersion = "1.0.0.0"
    parameters     = { account = { type = "string" } }
    resources = [{
      type       = "Microsoft.Storage/storageAccounts"
      apiVersion = "2023-01-01"
      name       = "[parameters('account')]"
      location   = "[resourceGroup().location]"
      sku        = { name = "Standard_LRS" }
      kind       = "StorageV2"
    }]
    outputs = {
      account = {
        type  = "string"
        value = "[resourceId('Microsoft.Storage/storageAccounts', parameters('account'))]"
      }
    }
  })
}

output "account" {
  value = jsondecode(azurerm_resource_group_template_deployment.test.output_content).account.value
}
