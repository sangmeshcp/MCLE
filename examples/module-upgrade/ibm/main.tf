terraform {
  required_providers {
    ibm = { source = "IBM-Cloud/ibm" }
  }
}

provider "ibm" {}

module "app" {
  source = "./module" # the test puts v1, then v2, here
}
