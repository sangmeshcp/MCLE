# verifies(L1): ibm/containerregistry: create_namespace, delete_namespace, list_namespace_details
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcemanager: list_resource_groups

data "ibm_resource_group" "default" {
  is_default = true
}

resource "ibm_cr_namespace" "test" {
  name              = "mcle-namespace"
  resource_group_id = data.ibm_resource_group.default.id
}
