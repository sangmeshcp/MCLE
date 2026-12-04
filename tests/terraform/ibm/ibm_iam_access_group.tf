# verifies(L1): ibm/iamaccessgroups: create_access_group, delete_access_group, get_access_group
# verifies(L1): ibm/iamidentity: get_token

resource "ibm_iam_access_group" "test" {
  name        = "mcle-group"
  description = "MCLE access group"
}
