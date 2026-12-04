# verifies(L1): ibm/eventnotifications: create_destination, delete_destination, get_destination
# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups

resource "ibm_resource_instance" "en" {
  name     = "mcle-en"
  service  = "event-notifications"
  plan     = "standard"
  location = "us-south"
}

resource "ibm_en_destination_webhook" "test" {
  instance_guid = ibm_resource_instance.en.guid
  name          = "mcle-webhook"
  type          = "webhook"
  description   = "MCLE webhook destination"
  config {
    params {
      verb = "post"
      url  = "https://example.com/hooks/mcle"
      custom_headers = {
        "Authorization" = "token"
      }
    }
  }
}
