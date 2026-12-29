# verifies(L1): ibm/iampolicymanagement: create_role, get_role, delete_role

resource "ibm_iam_custom_role" "test" {
  name         = "McleRole"
  display_name = "mcle role"
  service      = "kms"
  actions      = ["kms.secrets.create"]
}
