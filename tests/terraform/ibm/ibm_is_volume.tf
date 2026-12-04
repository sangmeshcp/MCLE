# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_volume, delete_volume, get_volume

resource "ibm_is_volume" "test" {
  name     = "mcle-vol"
  profile  = "general-purpose"
  zone     = "us-south-1"
  capacity = 20
}
