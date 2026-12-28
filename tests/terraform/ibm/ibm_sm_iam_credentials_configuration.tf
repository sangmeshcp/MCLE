# verifies(L1): ibm/secretsmanager: create_configuration, get_configuration, delete_configuration

resource "ibm_resource_instance" "sm" {
  name     = "mcle-sm-conf"
  service  = "secrets-manager"
  plan     = "trial"
  location = "us-south"
}

resource "ibm_sm_iam_credentials_configuration" "test" {
  instance_id = ibm_resource_instance.sm.guid
  region      = "us-south"
  name        = "mcle-iam"
  api_key     = "an-api-key-that-is-long-enough-for-the-provider"
}
