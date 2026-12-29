# verifies(L1): oci/apigateway: CreateApi, DeleteApi, GetApi

resource "oci_apigateway_api" "test" {
  compartment_id = "ocid1.tenancy.oc1..mcle"
  display_name   = "mcle-api"
  content        = "openapi: 3.0.0"
}
