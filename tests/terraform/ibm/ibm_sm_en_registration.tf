# verifies(L1): ibm/secretsmanager: create_notifications_registration, get_notifications_registration, delete_notifications_registration

resource "ibm_resource_instance" "sm" {
  name     = "mcle-sm-en"
  service  = "secrets-manager"
  plan     = "trial"
  location = "us-south"
}

resource "ibm_resource_instance" "en" {
  name     = "mcle-en"
  service  = "event-notifications"
  plan     = "lite"
  location = "us-south"
}

resource "ibm_sm_en_registration" "test" {
  instance_id                            = ibm_resource_instance.sm.guid
  region                                 = "us-south"
  event_notifications_instance_crn       = ibm_resource_instance.en.crn
  event_notifications_source_name        = "mcle-secrets"
  event_notifications_source_description = "secrets"
}
