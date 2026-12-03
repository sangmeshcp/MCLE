# verifies(L1): ibm/globaltagging: attach_tag, list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_vpc, delete_vpc, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "test" {
  name = "mcle-vpc"
  tags = ["mcle"]
}
