terraform {
  required_providers {
    ibm = { source = "IBM-Cloud/ibm" }
  }
}

resource "ibm_iam_access_group" "app" {
  name        = "orders-operators"
  description = "Order operators, v1"
}

# The public key of an SSH key cannot be changed.
resource "ibm_is_ssh_key" "deploy" {
  name       = "orders-deploy"
  public_key = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC/0QRngqf11KlQaoTnk3RdlZWhSBW486PH8xVxkPArpjztdSGkcLCr/15jAnnk8wBISlG2iGnTXa7ajQYtS7S7I2cMTswTdCFugQZvPdG6rIBtoNtEt78r4KDZ3C+fBD+MwWgg1iY03U3TtXsaJui7cq6yEbihJR0EbMYa68K0fKzQIiFm7AcMqPnsKoQ9+S2vGcKwvuxOnOkgM7mxqRT5M3vSLUKgYt6y1gCGwB7nfl8GTOQmVsrTN9TkgJ1GBze0CsQ2LUEz+D4tUhnhSAmN/3HFTeLtLT1KOrk5ed/vGJJzIII2XNGzIYFUXMUCEXGVYu8/dTODWd3NDXVBYGFB example"
}

resource "ibm_is_vpc" "app" {
  name = "orders"
}

resource "ibm_iam_service_id" "legacy" {
  name = "orders-legacy"
}
