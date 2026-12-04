# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_vpc, create_vpc_address_prefix, delete_vpc, delete_vpc_address_prefix, get_vpc, get_vpc_address_prefix, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name                      = "mcle-vpc"
  address_prefix_management = "manual"
}

resource "ibm_is_vpc_address_prefix" "test" {
  name = "mcle-prefix"
  zone = "us-south-1"
  vpc  = ibm_is_vpc.vpc.id
  cidr = "10.120.0.0/24"
}
