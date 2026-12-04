# verifies(L1): ibm/globaltagging: list_tags, search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/vpc: create_floating_ip, delete_floating_ip, get_floating_ip

resource "ibm_is_floating_ip" "test" {
  name = "mcle-fip"
  zone = "us-south-1"
}
