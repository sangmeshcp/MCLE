terraform {
  required_providers {
    azurerm = { source = "hashicorp/azurerm" }
  }
}

provider "azurerm" {
  features {}
}

module "app" {
  source = "./module" # the test puts v1, then v2, here
}
