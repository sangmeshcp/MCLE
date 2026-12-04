# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_public_gateway, create_vpc, delete_public_gateway, delete_vpc, get_public_gateway, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_public_gateway" "test" {
  name = "mcle-pgw"
  vpc  = ibm_is_vpc.vpc.id
  zone = "us-south-1"
}
