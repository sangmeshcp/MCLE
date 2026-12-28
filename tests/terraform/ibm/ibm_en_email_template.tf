# verifies(L1): ibm/eventnotifications: create_template, get_template, delete_template

resource "ibm_resource_instance" "en" {
  name     = "mcle-en-tpl"
  service  = "event-notifications"
  plan     = "standard"
  location = "us-south"
}

resource "ibm_en_email_template" "test" {
  instance_guid = ibm_resource_instance.en.guid
  name          = "mcle-template"
  type          = "smtp_custom.notification"
  description   = "mail"

  params {
    body    = base64encode("<p>hello</p>")
    subject = "hello"
  }
}
