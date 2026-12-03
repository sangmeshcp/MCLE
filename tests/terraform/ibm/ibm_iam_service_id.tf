# verifies(L1): ibm/iamidentity: create_service_id, delete_service_id, get_service_id, get_token

resource "ibm_iam_service_id" "test" {
  name        = "mcle-service-id"
  description = "MCLE test service ID"
}
