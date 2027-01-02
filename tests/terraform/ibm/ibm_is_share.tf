# verifies(L1): ibm/vpc: create_share, get_share, delete_share, create_share_mount_target, get_share_mount_target, delete_share_mount_target
resource "ibm_is_vpc" "v" {
  name = "mcle-share"
}

resource "ibm_is_share" "s" {
  name    = "mcle-share"
  profile = "dp2"
  size    = 100
  zone    = "us-south-1"
}

resource "ibm_is_share_mount_target" "t" {
  share = ibm_is_share.s.id
  name  = "mcle-target"
  vpc   = ibm_is_vpc.v.id
}
