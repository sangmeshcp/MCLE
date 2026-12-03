# verifies(L1): ibm/iamidentity: create_service_id, delete_service_id, get_service_id, get_token
# verifies(L1): ibm/iampolicymanagement: create_policy, delete_v2_policy, get_v2_policy, list_roles

resource "ibm_iam_service_id" "test" {
  name = "mcle-service-id"
}

resource "ibm_iam_service_policy" "test" {
  iam_service_id = ibm_iam_service_id.test.id
  roles          = ["Viewer"]

  resources {
    service = "kms"
  }
}
