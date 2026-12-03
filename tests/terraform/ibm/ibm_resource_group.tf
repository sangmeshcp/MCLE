# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcemanager: create_resource_group, delete_resource_group, get_resource_group

resource "ibm_resource_group" "test" {
  name = "mcle-rg"
}
