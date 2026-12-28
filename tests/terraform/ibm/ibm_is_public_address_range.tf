# verifies(L1): ibm/vpc: create_public_address_range, get_public_address_range, delete_public_address_range

resource "ibm_is_public_address_range" "test" {
  name               = "mcle-range"
  ipv4_address_count = 16
}
