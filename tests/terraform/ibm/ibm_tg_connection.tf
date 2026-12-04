# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/transitgateway: create_transit_gateway, create_transit_gateway_connection, delete_transit_gateway, delete_transit_gateway_connection, get_transit_gateway, get_transit_gateway_connection
# verifies(L1): ibm/vpc: create_vpc, delete_vpc, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_tg_gateway" "tg" {
  name     = "mcle-tg"
  location = "us-south"
  global   = false
}

resource "ibm_tg_connection" "test" {
  gateway      = ibm_tg_gateway.tg.id
  network_type = "vpc"
  name         = "mcle-vpc-conn"
  network_id   = ibm_is_vpc.vpc.crn
}
