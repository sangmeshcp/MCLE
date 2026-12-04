# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_subnet, create_subnet_reserved_ip, create_vpc, delete_subnet, delete_subnet_reserved_ip, delete_vpc, get_subnet, get_subnet_reserved_ip, get_vpc, list_security_groups, list_subnets, list_vpc_address_prefixes

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 256
}

resource "ibm_is_subnet_reserved_ip" "test" {
  subnet      = ibm_is_subnet.subnet.id
  name        = "mcle-reserved"
  auto_delete = false
}
