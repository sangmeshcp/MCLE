terraform {
  required_providers {
    google = { source = "hashicorp/google" }
  }
}

provider "google" {}

module "app" {
  source = "./module" # the test puts v1, then v2, here
}
