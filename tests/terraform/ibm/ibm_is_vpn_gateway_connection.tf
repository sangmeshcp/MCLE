# verifies(L1): ibm/vpc: create_vpn_gateway, get_vpn_gateway, delete_vpn_gateway, create_vpn_gateway_connection, get_vpn_gateway_connection, delete_vpn_gateway_connection, create_ike_policy, get_ike_policy, delete_ike_policy, create_ipsec_policy, get_ipsec_policy, delete_ipsec_policy

resource "ibm_is_vpc" "vpc" {
  name = "mcle-vpn-vpc"
}

resource "ibm_is_subnet" "subnet" {
  name                     = "mcle-vpn-subnet"
  vpc                      = ibm_is_vpc.vpc.id
  zone                     = "us-south-1"
  total_ipv4_address_count = 64
}

resource "ibm_is_ike_policy" "ike" {
  name                     = "mcle-ike"
  authentication_algorithm = "sha256"
  encryption_algorithm     = "aes256"
  dh_group                 = 14
  ike_version              = 2
}

resource "ibm_is_ipsec_policy" "ipsec" {
  name                     = "mcle-ipsec"
  authentication_algorithm = "sha256"
  encryption_algorithm     = "aes256"
  pfs                      = "group_14"
}

resource "ibm_is_vpn_gateway" "gateway" {
  name   = "mcle-vpn"
  subnet = ibm_is_subnet.subnet.id
  mode   = "route"
}

resource "ibm_is_vpn_gateway_connection" "test" {
  name          = "mcle-connection"
  vpn_gateway   = ibm_is_vpn_gateway.gateway.id
  preshared_key = "s3cretkey"
  peer {
    address = "203.0.113.9"
  }
  ike_policy   = ibm_is_ike_policy.ike.id
  ipsec_policy = ibm_is_ipsec_policy.ipsec.id
}
