# verifies(L1): ibm/iamaccessgroups: create_access_group, delete_access_group, get_access_group
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/iampolicymanagement: create_policy, delete_v2_policy, get_v2_policy, list_roles

resource "ibm_iam_access_group" "test" {
  name = "mcle-group"
}

resource "ibm_iam_access_group_policy" "test" {
  access_group_id = ibm_iam_access_group.test.id
  roles           = ["Viewer"]

  resources {
    service = "cloud-object-storage"
  }
}
