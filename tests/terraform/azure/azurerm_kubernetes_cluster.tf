# verifies(L1): azure/containerservice: ManagedClusters_CreateOrUpdate, ManagedClusters_Get, ManagedClusters_Delete, ManagedClusters_ListClusterUserCredentials

resource "azurerm_resource_group" "rg" {
  name     = "mcle-tf"
  location = "eastus"
}

resource "azurerm_kubernetes_cluster" "test" {
  name                = "mcle-aks"
  location            = azurerm_resource_group.rg.location
  resource_group_name = azurerm_resource_group.rg.name
  dns_prefix          = "mcleaks"
  default_node_pool {
    name       = "default"
    node_count = 1
    vm_size    = "Standard_D2s_v3"
  }
  node_provisioning_profile {
    mode = "Manual"
  }

  identity {
    type = "SystemAssigned"
  }
}
