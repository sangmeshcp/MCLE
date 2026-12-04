# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_vpc, create_vpc_routing_table, delete_vpc, delete_vpc_routing_table, get_vpc, get_vpc_routing_table, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_vpc_routing_table" "test" {
  name = "mcle-rt"
  vpc  = ibm_is_vpc.vpc.id
}
