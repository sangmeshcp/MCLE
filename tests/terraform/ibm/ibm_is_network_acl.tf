# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_network_acl, create_network_acl_rule, create_vpc, delete_network_acl, delete_network_acl_rule, delete_vpc, get_network_acl, get_vpc, list_network_acl_rules, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_network_acl" "test" {
  name = "mcle-acl"
  vpc  = ibm_is_vpc.vpc.id

  rules {
    name        = "allow-out"
    action      = "allow"
    source      = "0.0.0.0/0"
    destination = "0.0.0.0/0"
    direction   = "outbound"
  }
}
