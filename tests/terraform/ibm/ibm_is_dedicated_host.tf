# verifies(L1): ibm/vpc: create_dedicated_host, get_dedicated_host, delete_dedicated_host, create_dedicated_host_group, get_dedicated_host_group, delete_dedicated_host_group

resource "ibm_is_dedicated_host_group" "group" {
  name   = "mcle-hosts"
  class  = "bx2"
  family = "balanced"
  zone   = "us-south-1"
}

resource "ibm_is_dedicated_host" "test" {
  name       = "mcle-host"
  profile    = "bx2-host-152x608"
  host_group = ibm_is_dedicated_host_group.group.id
}
