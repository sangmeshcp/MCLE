# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/iampolicymanagement: create_v2_policy, delete_policy, get_policy, get_v2_policy, list_roles

resource "ibm_iam_authorization_policy" "test" {
  source_service_name = "cloud-object-storage"
  target_service_name = "kms"
  roles               = ["Reader"]
}
