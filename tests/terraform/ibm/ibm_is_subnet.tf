# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_subnet, create_vpc, delete_subnet, delete_vpc, get_subnet, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_subnet" "test" {
  name                     = "mcle-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}
