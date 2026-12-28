# verifies(L1): ibm/vpc: create_placement_group, get_placement_group, delete_placement_group

resource "ibm_is_placement_group" "test" {
  name     = "mcle-placement"
  strategy = "host_spread"
}
