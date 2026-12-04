# verifies(L1): ibm/iamidentity: create_api_key, create_service_id, delete_api_key, delete_service_id, get_api_key, get_service_id, get_token

resource "ibm_iam_service_id" "test" {
  name = "mcle-service-id"
}

resource "ibm_iam_service_api_key" "test" {
  name           = "mcle-api-key"
  iam_service_id = ibm_iam_service_id.test.iam_id
}
