# verifies(L1): azure/containerapps: ManagedEnvironments_CreateOrUpdate, ManagedEnvironments_Get, ManagedEnvironments_Delete, ContainerApps_CreateOrUpdate, ContainerApps_Get, ContainerApps_Delete, ContainerApps_ListSecrets

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_log_analytics_workspace" "law" {
  name                = "mcle-law"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  sku                 = "PerGB2018"
}

resource "azurerm_container_app_environment" "env" {
  name                       = "mcle-env"
  location                   = azurerm_resource_group.rg.location
  resource_group_name        = azurerm_resource_group.rg.name
  log_analytics_workspace_id = azurerm_log_analytics_workspace.law.id
  logs_destination           = "log-analytics"
}

resource "azurerm_container_app" "test" {
  name                         = "mcle-app"
  container_app_environment_id = azurerm_container_app_environment.env.id
  resource_group_name          = azurerm_resource_group.rg.name
  revision_mode                = "Single"
  template {
    container {
      name   = "app"
      image  = "mcr.microsoft.com/k8se/quickstart:latest"
      cpu    = 0.25
      memory = "0.5Gi"
    }
  }
}
