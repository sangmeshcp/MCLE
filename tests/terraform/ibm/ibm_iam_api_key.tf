# verifies(L1): ibm/iamidentity: create_api_key, delete_api_key, get_api_key, get_token

resource "ibm_iam_api_key" "test" {
  name        = "mcle-user-key"
  description = "User API key"
}
