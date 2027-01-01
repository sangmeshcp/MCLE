terraform {
  required_providers {
    oci = { source = "oracle/oci" }
  }
}

provider "oci" {}

module "app" {
  source = "./module" # the test puts v1, then v2, here
}
