# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_security_group, create_security_group_rule, create_vpc, delete_security_group, delete_security_group_rule, delete_vpc, get_security_group, get_security_group_rule, get_vpc, list_security_group_targets, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_security_group" "sg" {
  name = "mcle-sg"
  vpc  = ibm_is_vpc.vpc.id
}

resource "ibm_is_security_group_rule" "test" {
  group     = ibm_is_security_group.sg.id
  direction = "inbound"
  remote    = "10.0.0.0/8"

  tcp {
    port_min = 22
    port_max = 22
  }
}
