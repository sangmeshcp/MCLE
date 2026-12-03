# verifies(L1): ibm/globalcatalog: get_catalog_entry, get_child_objects, list_catalog_entries
# verifies(L1): ibm/globaltagging: search
# verifies(L1): ibm/iamidentity: get_token
# verifies(L1): ibm/resourcecontroller: create_resource_instance, delete_resource_instance, get_resource_instance
# verifies(L1): ibm/resourcemanager: list_resource_groups
# verifies(L1): ibm/secretsmanager: create_secret_group, delete_secret_group, get_secret_group

resource "ibm_resource_instance" "sm" {
  name     = "mcle-sm"
  service  = "secrets-manager"
  plan     = "trial"
  location = "us-south"
}

resource "ibm_sm_secret_group" "test" {
  instance_id = ibm_resource_instance.sm.guid
  region      = "us-south"
  name        = "mcle-group"
  description = "MCLE secret group"
}
