# verifies(L1): azure/arm: Metadata_Endpoints, ResourceGroups_CreateOrUpdate, ResourceGroups_Get, ResourceGroups_Delete
resource "azurerm_resource_group" "test" {
  name     = "mcle-tf-rg"
  location = "eastus"
  tags = {
    env = "test"
  }
}
