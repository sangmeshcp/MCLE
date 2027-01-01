terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

provider "aws" {
  region = "us-east-1"
}

module "app" {
  source = "./module" # the test puts v1, then v2, here
}
