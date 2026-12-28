# verifies(L1): ibm/eventnotifications: create_smtp_configuration, get_smtp_configuration, delete_smtp_configuration, create_smtp_user, get_smtp_user, delete_smtp_user

resource "ibm_resource_instance" "en" {
  name     = "mcle-en-smtp"
  service  = "event-notifications"
  plan     = "standard"
  location = "us-south"
}

resource "ibm_en_smtp_configuration" "test" {
  instance_id   = ibm_resource_instance.en.guid
  name          = "mcle-smtp"
  description   = "mail"
  domain        = "mail.example.com"
}

resource "ibm_en_smtp_user" "test" {
  instance_id  = ibm_resource_instance.en.guid
  smtp_config_id = ibm_en_smtp_configuration.test.en_smtp_configuration_id
  description    = "app"
}
