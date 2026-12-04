# verifies(L1): ibm/iamidentity: create_profile, delete_profile, get_profile, get_token
# verifies(L1): ibm/iampolicymanagement: create_policy, delete_v2_policy, get_v2_policy, list_roles

resource "ibm_iam_trusted_profile" "test" {
  name = "mcle-profile"
}

resource "ibm_iam_trusted_profile_policy" "test" {
  profile_id = ibm_iam_trusted_profile.test.id
  roles      = ["Viewer"]

  resources {
    service = "kms"
  }
}
