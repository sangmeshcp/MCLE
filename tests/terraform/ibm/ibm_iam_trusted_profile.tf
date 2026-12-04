# verifies(L1): ibm/iamidentity: create_profile, delete_profile, get_profile, get_token

resource "ibm_iam_trusted_profile" "test" {
  name        = "mcle-profile"
  description = "MCLE trusted profile"
}
